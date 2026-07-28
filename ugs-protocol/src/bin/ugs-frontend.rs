//! `ugs-frontend` — the GameStream network-facing service.
//!
//! Owns pairing, the HTTP(S) GameStream API, RTSP negotiation, and mDNS advertisement. Talks to
//! `ugs-backend` over `org.ugs.Backend` on the D-Bus session bus for everything that
//! touches the compositor/session state machine.

use std::io::IsTerminal;
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_shutdown::ShutdownManager;
use clap::Parser;
use serde::Deserialize;
use tokio::signal::unix::{signal, SignalKind};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;
use ugs_apps::ApplicationConfig;
use ugs_apps::ApplicationScannerConfig;

use ugs_backend::ShutdownReason;
use ugs_protocol::backend_client;
use ugs_protocol::clients::ClientManager;
use ugs_protocol::discovery::MdnsDiscovery;
use ugs_protocol::rtsp::RtspServer;
use ugs_protocol::service::{GameStreamService, WebserverConfig};
use ugs_protocol::tls::build_server_config;
use ugs_protocol::tls_bootstrap;
use ugs_stream::StreamConfig;

/// How long to wait between retries while the backend's D-Bus name isn't reachable yet.
const BACKEND_CONNECT_RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Give the backend up to a minute to finish its GPU/compositor probe on startup.
const BACKEND_CONNECT_MAX_ATTEMPTS: u32 = 60;

#[derive(Parser, Debug)]
#[clap(version)]
struct Args {
	/// Path to the configuration file (shared with `ugs-backend` — each service reads
	/// only the sections it needs and ignores the rest).
	config: PathBuf,
}

/// Frontend-relevant slice of the shared `config.toml`.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
struct Config {
	/// Name of the Ultimate Gaming Server host.
	name: String,
	/// Address to bind to.
	address: String,
	/// Configuration for the webserver.
	webserver: WebserverConfig,
	/// Stream port + video/audio/control stream configuration (needed for RTSP DESCRIBE
	/// negotiation — the actual pipeline construction is backend-side).
	stream: StreamConfig,
	/// List of applications to expose to clients.
	#[serde(rename = "application")]
	applications: Vec<ApplicationConfig>,
	/// List of scanners that dynamically add applications when started.
	#[serde(rename = "application_scanner")]
	application_scanners: Vec<ApplicationScannerConfig>,
}

impl Default for Config {
	fn default() -> Self {
		Self {
			name: "Ultimate Gaming Server".to_string(),
			address: "0.0.0.0".to_string(),
			webserver: WebserverConfig::default(),
			stream: StreamConfig::default(),
			applications: Vec::new(),
			application_scanners: Vec::new(),
		}
	}
}

impl Config {
	fn load(path: &Path) -> Result<Self, ()> {
		let contents = ugs_config::read_with_fallback(path).map_err(|e| tracing::error!("{e}"))?;
		let mut config: Config =
			toml::from_str(&contents).map_err(|e| tracing::error!("Failed to parse configuration file: {e}"))?;

		let cert_path = config.webserver.certificate.to_string_lossy().to_string();
		let cert_path =
			shellexpand::full(&cert_path).map_err(|e| tracing::warn!("Failed to expand certificate path: {e}"))?;
		config.webserver.certificate = cert_path.to_string().into();

		let private_key_path = config.webserver.private_key.to_string_lossy().to_string();
		let private_key_path = shellexpand::full(&private_key_path)
			.map_err(|e| tracing::warn!("Failed to expand private key path: {e}"))?;
		config.webserver.private_key = private_key_path.to_string().into();

		Ok(config)
	}
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), ()> {
	let args = Args::parse();

	tracing_subscriber::registry()
		.with(tracing_subscriber::fmt::layer().with_ansi(std::io::stdout().is_terminal()))
		.with(EnvFilter::try_from_env("UGS_LOG").unwrap_or_else(|_| EnvFilter::new("error")))
		.init();

	let mut config = Config::load(&args.config)?;
	tracing::debug!("Using configuration:\n{config:#?}");

	let scanned_applications = ugs_apps::scan_applications(&config.application_scanners);
	tracing::debug!("Adding scanned applications:\n{scanned_applications:#?}");
	config.applications.extend(scanned_applications);
	ugs_apps::resolve_missing_boxart(&mut config.applications);

	let shutdown = ShutdownManager::new();
	tokio::spawn({
		let shutdown = shutdown.clone();
		async move {
			let mut terminate = signal(SignalKind::terminate()).unwrap();
			tokio::select! {
				_ = tokio::signal::ctrl_c() => {
					tracing::info!("Received SIGINT, shutting down...");
				},
				_ = terminate.recv() => {
					tracing::info!("Received SIGTERM, shutting down...");
				}
			}
			shutdown.trigger_shutdown(ShutdownReason::AppQuit).ok();
		}
	});

	let (cert, pkey) =
		tls_bootstrap::load_or_create_certificate(&config.webserver.certificate, &config.webserver.private_key)?;

	tracing::info!("Connecting to ugs-backend...");
	let backend = backend_client::connect(BACKEND_CONNECT_RETRY_INTERVAL, BACKEND_CONNECT_MAX_ATTEMPTS).await?;
	tracing::info!("Connected to ugs-backend.");

	let client_manager = ClientManager::new(cert.clone(), pkey)?;

	let _rtsp_server = RtspServer::new(
		config.address.clone(),
		config.stream.port,
		config.stream.video.clone(),
		config.stream.audio.clone(),
		config.stream.control.clone(),
		backend.clone(),
		shutdown.clone(),
	);

	let service = Arc::new(
		GameStreamService::new(
			config.name.clone(),
			config.stream.port,
			config.webserver.clone(),
			config.applications.clone(),
			client_manager.persistent_state().get_uuid()?.to_string(),
			cert,
			client_manager,
			backend,
			shutdown.clone(),
			args.config.clone(),
		)
		.await?,
	);

	let http_address = (config.address.as_str(), config.webserver.port)
		.to_socket_addrs()
		.map_err(|e| {
			tracing::error!(
				"Failed to resolve address '{}' port {}: {e}",
				config.address,
				config.webserver.port
			)
		})?
		.next()
		.ok_or_else(|| {
			tracing::error!(
				"Failed to resolve address '{}' port {}",
				config.address,
				config.webserver.port
			)
		})?;
	ugs_webserver::serve_http(http_address, service.clone(), shutdown.clone(), ShutdownReason::HttpShutdown);

	let https_address = (config.address.as_str(), config.webserver.port_https)
		.to_socket_addrs()
		.map_err(|e| {
			tracing::error!(
				"Failed to resolve address '{}' port {}: {e}",
				config.address,
				config.webserver.port_https
			)
		})?
		.next()
		.ok_or_else(|| {
			tracing::error!(
				"Failed to resolve address '{}' port {}",
				config.address,
				config.webserver.port_https
			)
		})?;
	let tls_config = build_server_config(&config.webserver.certificate, &config.webserver.private_key)?;
	ugs_webserver::serve_https(
		https_address,
		tls_config,
		service,
		shutdown.clone(),
		ShutdownReason::HttpsShutdown,
	);

	let _discovery = MdnsDiscovery::spawn(&config.address, config.webserver.port, &config.name);

	tracing::info!("Ultimate Gaming Server frontend is ready and waiting for connections.");

	shutdown.wait_shutdown_triggered().await;
	drop((_rtsp_server, _discovery));

	let exit_code = shutdown.wait_shutdown_complete().await;
	tracing::debug!("Successfully waited for shutdown to complete.");
	std::process::exit(exit_code as i32);
}
