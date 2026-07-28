//! HTTP routing and the auth gate for the admin web UI. Implements `ugs_webserver::HttpHandler`
//! -- `ugs-webserver` owns the transport (listening, accept loop), this only ever receives an
//! already-accepted request to dispatch. Plain HTTP only (LAN-only admin tool, no TLS cert
//! bootstrap needed here).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use askama::Template;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::{Method, Request, Response, StatusCode};
use serde::Deserialize;

use ugs_apps::ApplicationConfig;
use ugs_backend::dbus::{
	AudioStreamConfigDto, CompositorConfigDto, ControlStreamConfigDto, GamepadConfigDto, HomeButtonConfigDto,
	KeyboardConfigDto, ReconfigurableConfigDto, VideoStreamConfigDto,
};
use ugs_protocol::backend_client::BackendProxy;
use ugs_protocol::state::PersistentState;
use ugs_webserver::HttpHandler;

use crate::auth::{verify_password, Sessions};
use crate::config;

const SESSION_COOKIE: &str = "ugs_admin_session";
const MAX_BODY_BYTES: usize = 16 * 1024;

pub struct AdminService {
	config_path: PathBuf,
	sessions: Sessions,
	backend: BackendProxy<'static>,
	persistent_state: PersistentState,
}

impl AdminService {
	pub fn new(config_path: PathBuf, backend: BackendProxy<'static>, persistent_state: PersistentState) -> Self {
		Self {
			config_path,
			sessions: Sessions::new(),
			backend,
			persistent_state,
		}
	}

	fn session_token_from(request: &Request<hyper::body::Incoming>) -> Option<String> {
		let cookie_header = request.headers().get(hyper::header::COOKIE)?.to_str().ok()?;
		cookie_header.split(';').find_map(|part| part.trim().strip_prefix(&format!("{SESSION_COOKIE}="))).map(str::to_string)
	}

	fn is_authenticated(&self, request: &Request<hyper::body::Incoming>) -> bool {
		Self::session_token_from(request)
			.map(|token| self.sessions.is_valid(&token))
			.unwrap_or(false)
	}

	async fn read_form<T: for<'de> Deserialize<'de>>(request: Request<hyper::body::Incoming>) -> Result<T, String> {
		let body = Limited::new(request.into_body(), MAX_BODY_BYTES)
			.collect()
			.await
			.map_err(|e| format!("Failed to read request body: {e}"))?
			.to_bytes();
		serde_urlencoded::from_bytes(&body).map_err(|e| format!("Invalid form body: {e}"))
	}

	// -- Login / logout --------------------------------------------------------------------

	fn login_page(error: Option<String>) -> Response<Full<Bytes>> {
		html_response(LoginTemplate { error }.render())
	}

	async fn login_submit(&self, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
		#[derive(Deserialize)]
		struct LoginForm {
			password: String,
		}

		let form: LoginForm = match Self::read_form(request).await {
			Ok(form) => form,
			Err(e) => return Self::login_page(Some(e)),
		};

		let Ok(server_config) = config::load(&self.config_path) else {
			return Self::login_page(Some("Impossible de lire la configuration.".to_string()));
		};
		let Some(hash) = server_config.admin.password_hash else {
			return Self::login_page(Some(
				"Aucun mot de passe admin configuré -- voir `ugs-admin set-password`.".to_string(),
			));
		};

		if !verify_password(&form.password, &hash) {
			return Self::login_page(Some("Mot de passe incorrect.".to_string()));
		}

		let token = self.sessions.create();
		let mut response = redirect("/");
		if let Ok(value) = format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict").parse() {
			response.headers_mut().insert(hyper::header::SET_COOKIE, value);
		}
		response
	}

	fn logout(&self, request: &Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
		if let Some(token) = Self::session_token_from(request) {
			self.sessions.remove(&token);
		}
		let mut response = redirect("/login");
		if let Ok(value) = format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0").parse() {
			response.headers_mut().insert(hyper::header::SET_COOKIE, value);
		}
		response
	}

	// -- Dashboard ---------------------------------------------------------------------------

	async fn dashboard(&self) -> Response<Full<Bytes>> {
		let server_config = match config::load(&self.config_path) {
			Ok(c) => c,
			Err(e) => return internal_error(e),
		};

		let hdr_capable = self.backend.get_capabilities().await.unwrap_or(false);
		let session = match self.backend.get_session_context().await {
			Ok((true, context)) => Some(SessionView {
				app_title: context.application.title,
				resolution: format!("{}x{}", context.resolution.0, context.resolution.1),
				refresh_rate: context.refresh_rate,
				hdr_label: yes_no(context.hdr).to_string(),
			}),
			_ => None,
		};

		html_response(
			DashboardTemplate {
				server_name: server_config.name,
				session,
				hdr_capable_label: yes_no(hdr_capable).to_string(),
			}
			.render(),
		)
	}

	// -- Apps ----------------------------------------------------------------------------------

	async fn apps_page(&self) -> Response<Full<Bytes>> {
		let server_config = match config::load(&self.config_path) {
			Ok(c) => c,
			Err(e) => return internal_error(e),
		};

		// Scanners (Steam library, Lutris/.desktop shortcuts, ...) discover games at runtime;
		// none of that is written to config.toml, so showing only the `application` array (as
		// this page used to) hid every game that isn't manually configured. Re-run the same
		// scan ugs-backend/ugs-frontend do at their own startup so this page reflects what a
		// client actually sees in /applist.
		let mut scanned = ugs_apps::scan_applications(&server_config.application_scanners);
		ugs_apps::resolve_missing_boxart(&mut scanned);
		let scanned_applications = scanned.into_iter().map(app_view).collect();

		let scanners = server_config
			.application_scanners
			.iter()
			.map(scanner_view)
			.collect();

		let applications = server_config.applications.into_iter().map(app_view).collect();
		html_response(
			AppsTemplate {
				applications,
				scanned_applications,
				scanners,
			}
			.render(),
		)
	}

	async fn boxart(&self, params: &std::collections::HashMap<String, String>) -> Response<Full<Bytes>> {
		let Some(path) = params.get("path") else {
			return bad_request("Missing 'path' query parameter.".to_string());
		};
		let bytes = match std::fs::read(path) {
			Ok(bytes) => bytes,
			Err(e) => {
				tracing::debug!("Failed to read boxart at '{path}': {e}");
				return not_found();
			},
		};
		let content_type = match std::path::Path::new(path).extension().and_then(|e| e.to_str()) {
			Some("png") => "image/png",
			Some("webp") => "image/webp",
			Some("gif") => "image/gif",
			_ => "image/jpeg",
		};
		Response::builder()
			.status(StatusCode::OK)
			.header("content-type", content_type)
			.header("cache-control", "private, max-age=3600")
			.body(Full::new(Bytes::from(bytes)))
			.unwrap_or_else(|_| internal_error("Failed to build response.".to_string()))
	}

	async fn apps_add(&self, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
		#[derive(Deserialize)]
		struct AddAppForm {
			title: String,
			command: String,
			#[serde(default)]
			boxart: String,
		}

		let form: AddAppForm = match Self::read_form(request).await {
			Ok(form) => form,
			Err(e) => return bad_request(e),
		};

		let mut server_config = match config::load(&self.config_path) {
			Ok(c) => c,
			Err(e) => return internal_error(e),
		};
		server_config.applications.push(ApplicationConfig {
			title: form.title,
			boxart: if form.boxart.trim().is_empty() {
				None
			} else {
				Some(form.boxart.trim().into())
			},
			command: form.command.split_whitespace().map(str::to_string).collect(),
			pre_command: Vec::new(),
			post_command: Vec::new(),
			stdout: None,
			stderr: None,
			launch_timeout_secs: ugs_apps::default_launch_timeout(),
		});

		if let Err(e) = config::save_applications(&self.config_path, &server_config.applications) {
			return internal_error(e);
		}
		redirect("/apps")
	}

	async fn apps_delete(&self, index: usize) -> Response<Full<Bytes>> {
		let mut server_config = match config::load(&self.config_path) {
			Ok(c) => c,
			Err(e) => return internal_error(e),
		};
		if index >= server_config.applications.len() {
			return bad_request("No such application.".to_string());
		}
		server_config.applications.remove(index);
		if let Err(e) = config::save_applications(&self.config_path, &server_config.applications) {
			return internal_error(e);
		}
		redirect("/apps")
	}

	// -- Paired clients --------------------------------------------------------------------

	async fn clients_page(&self, pin_error: Option<String>) -> Response<Full<Bytes>> {
		let paired = match self.persistent_state.list_paired_clients() {
			Ok(paired) => paired,
			Err(()) => return internal_error("Failed to read paired-client list.".to_string()),
		};
		let (legacy_clients, legacy_certs) = match self.persistent_state.legacy_pairings() {
			Ok(legacy) => legacy,
			Err(()) => return internal_error("Failed to read legacy pairing state.".to_string()),
		};

		let clients = paired
			.into_iter()
			.map(|c| ClientView {
				unique_id: c.unique_id,
				cert_fingerprint: c.cert_fingerprint,
				paired_at_display: format_unix_timestamp(c.paired_at),
			})
			.collect();

		// Best-effort: the GameStream service being briefly unreachable shouldn't break the
		// rest of this page, just show no pending pairing requests.
		let webserver_port = config::load(&self.config_path).map(|c| c.webserver_port).unwrap_or(47989);
		let pending = crate::gamestream_client::pending_pairings(webserver_port)
			.await
			.unwrap_or_else(|e| {
				tracing::warn!("Failed to fetch pending pairings: {e}");
				Vec::new()
			});

		html_response(
			ClientsTemplate {
				clients,
				legacy_count: legacy_clients.len().max(legacy_certs.len()),
				pending,
				pin_error,
			}
			.render(),
		)
	}

	async fn clients_unpair(&self, unique_id: &str) -> Response<Full<Bytes>> {
		match self.persistent_state.remove_paired_client(unique_id) {
			Ok(_) => redirect("/clients"),
			Err(()) => internal_error("Failed to persist unpair.".to_string()),
		}
	}

	async fn clients_submit_pin(&self, unique_id: &str, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
		#[derive(Deserialize)]
		struct PinForm {
			pin: String,
		}
		let form: PinForm = match Self::read_form(request).await {
			Ok(form) => form,
			Err(e) => return self.clients_page(Some(e)).await,
		};

		let webserver_port = match config::load(&self.config_path) {
			Ok(c) => c.webserver_port,
			Err(e) => return internal_error(e),
		};

		match crate::gamestream_client::submit_pin(webserver_port, unique_id, &form.pin).await {
			Ok(()) => redirect("/clients"),
			Err(e) => self.clients_page(Some(e)).await,
		}
	}

	async fn clients_clear_legacy(&self) -> Response<Full<Bytes>> {
		match self.persistent_state.clear_legacy_pairings() {
			Ok(()) => redirect("/clients"),
			Err(()) => internal_error("Failed to clear legacy pairings.".to_string()),
		}
	}

	// -- Configuration (server identity + stream/compositor sections) -----------------------

	async fn configuration_page(&self, message: Option<String>) -> Response<Full<Bytes>> {
		let server_config = match config::load(&self.config_path) {
			Ok(c) => c,
			Err(e) => return internal_error(e),
		};
		let reconfigurable = match config::load_reconfigurable(&self.config_path) {
			Ok(r) => r,
			Err(e) => return internal_error(e),
		};

		html_response(
			ConfigurationTemplate {
				message,
				name: server_config.name,
				address: reconfigurable.address,
				stream_timeout: reconfigurable.stream_timeout,
				video_port: reconfigurable.video.port,
				video_fec_percentage: reconfigurable.video.fec_percentage,
				video_encrypt: reconfigurable.video.encrypt,
				video_log_frame_spikes: reconfigurable.video.log_frame_spikes,
				video_import: reconfigurable.video.import as u8,
				video_convert: reconfigurable.video.convert as u8,
				video_encoder: reconfigurable.video.encoder as u8,
				audio_port: reconfigurable.audio.port,
				control_port: reconfigurable.control.port,
				home_hold_ms: reconfigurable.control.gamepad.home_button.hold_ms,
				home_rumble_duration_ms: reconfigurable.control.gamepad.home_button.rumble_duration_ms,
				home_rumble_intensity: reconfigurable.control.gamepad.home_button.rumble_intensity,
				home_suppress: reconfigurable.control.gamepad.home_button.suppress_home,
				compositor_gpu: reconfigurable.compositor.gpu.unwrap_or_default(),
				compositor_hdr: reconfigurable.compositor.hdr,
				keyboard_layout: reconfigurable.compositor.keyboard.layout,
				keyboard_variant: reconfigurable.compositor.keyboard.variant,
				keyboard_model: reconfigurable.compositor.keyboard.model,
				keyboard_options: reconfigurable.compositor.keyboard.options.unwrap_or_default(),
			}
			.render(),
		)
	}

	async fn configuration_save(&self, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
		#[derive(Deserialize)]
		struct ConfigForm {
			name: String,
			address: String,
			stream_timeout: u64,
			video_port: u16,
			video_fec_percentage: u8,
			#[serde(default)]
			video_encrypt: bool,
			#[serde(default)]
			video_log_frame_spikes: bool,
			video_import: u8,
			video_convert: u8,
			video_encoder: u8,
			audio_port: u16,
			control_port: u16,
			home_hold_ms: u64,
			home_rumble_duration_ms: u64,
			home_rumble_intensity: f64,
			#[serde(default)]
			home_suppress: bool,
			#[serde(default)]
			compositor_gpu: String,
			#[serde(default)]
			compositor_hdr: bool,
			keyboard_layout: String,
			#[serde(default)]
			keyboard_variant: String,
			#[serde(default)]
			keyboard_model: String,
			#[serde(default)]
			keyboard_options: String,
		}

		let form: ConfigForm = match Self::read_form(request).await {
			Ok(form) => form,
			Err(e) => return bad_request(e),
		};

		let candidate = ReconfigurableConfigDto {
			address: form.address.clone(),
			stream_timeout: form.stream_timeout,
			compositor: CompositorConfigDto {
				gpu: form.compositor_gpu.clone(),
				hdr: form.compositor_hdr,
				keyboard: KeyboardConfigDto {
					layout: form.keyboard_layout.clone(),
					variant: form.keyboard_variant.clone(),
					model: form.keyboard_model.clone(),
					options: form.keyboard_options.clone(),
				},
			},
			video: VideoStreamConfigDto {
				port: form.video_port,
				fec_percentage: form.video_fec_percentage,
				encrypt: form.video_encrypt,
				log_frame_spikes: form.video_log_frame_spikes,
				import: form.video_import,
				convert: form.video_convert,
				encoder: form.video_encoder,
			},
			audio: AudioStreamConfigDto { port: form.audio_port },
			control: ControlStreamConfigDto {
				port: form.control_port,
				gamepad: GamepadConfigDto {
					home_button: HomeButtonConfigDto {
						hold_ms: form.home_hold_ms,
						rumble_duration_ms: form.home_rumble_duration_ms,
						rumble_intensity: form.home_rumble_intensity,
						suppress_home: form.home_suppress,
					},
				},
			},
		};

		// Classify first (purely informational, no side effect) so the message below can
		// explain what's about to change, then persist to disk and apply live in ugs-backend --
		// see SessionManager::apply_config's docs for why this is safe unconditionally: it only
		// ever affects the *next* session, never one already running.
		let outcome = self.backend.reconfigure(candidate.clone()).await.ok().map(|(_diff, outcome)| outcome);

		if let Err(e) = config::save_reconfigurable(&self.config_path, &form.name, &candidate) {
			return internal_error(e);
		}

		let message = match self.backend.apply_reconfigure(candidate).await {
			Ok(()) => outcome_message(outcome),
			Err(e) => {
				tracing::warn!("Failed to apply config change live: {e}");
				"Enregistré, mais l'application au backend a échoué -- il relira quand même ce fichier à son prochain démarrage.".to_string()
			},
		};
		self.configuration_page(Some(message)).await
	}
}

fn outcome_message(outcome: Option<u8>) -> String {
	let tier = match outcome {
		Some(0) => "sans incidence sur une session déjà lancée",
		Some(1) => "l'encodeur sera reconstruit à la prochaine session",
		Some(2) => "une session déjà active devra être relancée (quitter/reconnecter dans Moonlight) pour en profiter",
		_ => "sévérité inconnue",
	};
	format!("Enregistré et appliqué ({tier}). Prend effet dès la prochaine session -- aucun redémarrage de service requis.")
}

#[async_trait::async_trait]
impl HttpHandler for AdminService {
	async fn handle(
		&self,
		request: Request<hyper::body::Incoming>,
		_local_address: Option<SocketAddr>,
		_mac_address: Option<String>,
		_https: bool,
		_peer_cert_fingerprint: Option<String>,
	) -> Response<Full<Bytes>> {
		let method = request.method().clone();
		let path = request.uri().path().to_string();

		if method == Method::GET && path == "/login" {
			return Self::login_page(None);
		}
		if method == Method::POST && path == "/login" {
			return self.login_submit(request).await;
		}

		if !self.is_authenticated(&request) {
			return redirect("/login");
		}

		match (method.clone(), path.as_str()) {
			(Method::POST, "/logout") => self.logout(&request),
			(Method::GET, "/") => self.dashboard().await,
			(Method::GET, "/apps") => self.apps_page().await,
			(Method::GET, "/apps/boxart") => {
				let params: std::collections::HashMap<String, String> = request
					.uri()
					.query()
					.and_then(|q| serde_urlencoded::from_str(q).ok())
					.unwrap_or_default();
				self.boxart(&params).await
			},
			(Method::POST, "/apps/add") => self.apps_add(request).await,
			(Method::GET, "/clients") => self.clients_page(None).await,
			(Method::POST, "/clients/legacy/clear") => self.clients_clear_legacy().await,
			(Method::GET, "/configuration") => self.configuration_page(None).await,
			(Method::POST, "/configuration") => self.configuration_save(request).await,
			(Method::POST, _) if path.starts_with("/apps/") && path.ends_with("/delete") => {
				let index_str = &path["/apps/".len()..path.len() - "/delete".len()];
				match index_str.parse::<usize>() {
					Ok(index) => self.apps_delete(index).await,
					Err(_) => bad_request("Invalid application index.".to_string()),
				}
			},
			(Method::POST, _) if path.starts_with("/clients/") && path.ends_with("/unpair") => {
				let id = &path["/clients/".len()..path.len() - "/unpair".len()];
				self.clients_unpair(id).await
			},
			(Method::POST, _) if path.starts_with("/clients/pending/") && path.ends_with("/pin") => {
				let id = &path["/clients/pending/".len()..path.len() - "/pin".len()];
				let id = id.to_string();
				self.clients_submit_pin(&id, request).await
			},
			_ => not_found(),
		}
	}
}

// -- View models + templates ------------------------------------------------------------------

struct SessionView {
	app_title: String,
	resolution: String,
	refresh_rate: u32,
	hdr_label: String,
}

struct AppView {
	title: String,
	command_display: String,
	boxart_url: Option<String>,
}

fn app_view(app: ApplicationConfig) -> AppView {
	AppView {
		title: app.title,
		command_display: app.command.join(" "),
		boxart_url: app.boxart.map(|path| format!("/apps/boxart?path={}", percent_encode(&path.to_string_lossy()))),
	}
}

/// Percent-encode a value for use in a URL query parameter. Boxart paths are plain
/// filesystem paths in practice, but encode properly regardless of what a scanner or the
/// admin themselves puts there.
fn percent_encode(value: &str) -> String {
	let mut encoded = String::with_capacity(value.len());
	for byte in value.bytes() {
		match byte {
			b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(byte as char),
			_ => encoded.push_str(&format!("%{byte:02X}")),
		}
	}
	encoded
}

struct ScannerView {
	kind: String,
	detail: String,
}

fn scanner_view(scanner: &ugs_apps::ApplicationScannerConfig) -> ScannerView {
	match scanner {
		ugs_apps::ApplicationScannerConfig::Steam(config) => ScannerView {
			kind: "Steam".to_string(),
			detail: format!("Bibliothèque : {}", config.library.display()),
		},
		ugs_apps::ApplicationScannerConfig::Desktop(config) => ScannerView {
			kind: "Raccourcis .desktop".to_string(),
			detail: format!(
				"Dossiers : {}",
				config.directories.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ")
			),
		},
	}
}

struct ClientView {
	unique_id: String,
	cert_fingerprint: String,
	paired_at_display: String,
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate {
	error: Option<String>,
}

#[derive(Template)]
#[template(path = "dashboard.html")]
struct DashboardTemplate {
	server_name: String,
	session: Option<SessionView>,
	hdr_capable_label: String,
}

#[derive(Template)]
#[template(path = "apps.html")]
struct AppsTemplate {
	applications: Vec<AppView>,
	scanned_applications: Vec<AppView>,
	scanners: Vec<ScannerView>,
}

#[derive(Template)]
#[template(path = "clients.html")]
struct ClientsTemplate {
	clients: Vec<ClientView>,
	legacy_count: usize,
	pending: Vec<String>,
	pin_error: Option<String>,
}

#[derive(Template)]
#[template(path = "configuration.html")]
struct ConfigurationTemplate {
	message: Option<String>,
	name: String,
	address: String,
	stream_timeout: u64,
	video_port: u16,
	video_fec_percentage: u8,
	video_encrypt: bool,
	video_log_frame_spikes: bool,
	video_import: u8,
	video_convert: u8,
	video_encoder: u8,
	audio_port: u16,
	control_port: u16,
	home_hold_ms: u64,
	home_rumble_duration_ms: u64,
	home_rumble_intensity: f64,
	home_suppress: bool,
	compositor_gpu: String,
	compositor_hdr: bool,
	keyboard_layout: String,
	keyboard_variant: String,
	keyboard_model: String,
	keyboard_options: String,
}

// -- Helpers -----------------------------------------------------------------------------------

fn yes_no(value: bool) -> &'static str {
	if value {
		"Oui"
	} else {
		"Non"
	}
}

fn format_unix_timestamp(secs: u64) -> String {
	let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
	if secs > now {
		return "à l'instant".to_string();
	}
	let elapsed = now - secs;
	if elapsed < 60 {
		"à l'instant".to_string()
	} else if elapsed < 3600 {
		format!("il y a {} min", elapsed / 60)
	} else if elapsed < 86400 {
		format!("il y a {} h", elapsed / 3600)
	} else {
		format!("il y a {} j", elapsed / 86400)
	}
}

fn html_response(rendered: askama::Result<String>) -> Response<Full<Bytes>> {
	match rendered {
		Ok(body) => Response::builder()
			.status(StatusCode::OK)
			.header("content-type", "text/html; charset=utf-8")
			.body(Full::new(Bytes::from(body)))
			.unwrap_or_else(|_| internal_error("Failed to build response.".to_string())),
		Err(e) => internal_error(format!("Template error: {e}")),
	}
}

fn redirect(location: &str) -> Response<Full<Bytes>> {
	Response::builder()
		.status(StatusCode::SEE_OTHER)
		.header("location", location)
		.body(Full::new(Bytes::new()))
		.unwrap_or_else(|_| internal_error("Failed to build redirect.".to_string()))
}

fn bad_request(message: String) -> Response<Full<Bytes>> {
	Response::builder()
		.status(StatusCode::BAD_REQUEST)
		.body(Full::new(Bytes::from(message)))
		.unwrap()
}

fn internal_error(message: String) -> Response<Full<Bytes>> {
	tracing::error!("{message}");
	Response::builder()
		.status(StatusCode::INTERNAL_SERVER_ERROR)
		.body(Full::new(Bytes::from(message)))
		.unwrap()
}

fn not_found() -> Response<Full<Bytes>> {
	Response::builder()
		.status(StatusCode::NOT_FOUND)
		.body(Full::new(Bytes::from("Not found")))
		.unwrap()
}
