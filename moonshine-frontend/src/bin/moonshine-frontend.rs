//! `moonshine-frontend` — the GameStream network-facing service.
//!
//! Owns pairing, the HTTP(S) GameStream API, RTSP negotiation, and mDNS advertisement. Talks to
//! `moonshine-backend` over `org.moonshine.Backend` on the D-Bus session bus for everything that
//! touches the compositor/session state machine.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::time::Duration;

use async_shutdown::ShutdownManager;
use clap::Parser;
use moonshine_apps::ApplicationConfig;
use moonshine_apps::ApplicationScannerConfig;
use serde::Deserialize;
use tokio::signal::unix::{signal, SignalKind};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

use moonshine_backend::session::stream::StreamConfig;
use moonshine_backend::ShutdownReason;
use moonshine_frontend::backend_client;
use moonshine_frontend::clients::ClientManager;
use moonshine_frontend::discovery::MdnsDiscovery;
use moonshine_frontend::rtsp::RtspServer;
use moonshine_frontend::tls;
use moonshine_frontend::webserver::{Webserver, WebserverConfig};

/// How long to wait between retries while the backend's D-Bus name isn't reachable yet.
const BACKEND_CONNECT_RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Give the backend up to a minute to finish its GPU/compositor probe on startup.
const BACKEND_CONNECT_MAX_ATTEMPTS: u32 = 60;

#[derive(Parser, Debug)]
#[clap(version)]
struct Args {
	/// Path to the configuration file (shared with `moonshine-backend` — each service reads
	/// only the sections it needs and ignores the rest).
	config: PathBuf,
}

/// Frontend-relevant slice of the shared `config.toml`.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
struct Config {
	/// Name of the Moonshine host.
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
			name: "Moonshine".to_string(),
			address: "0.0.0.0".to_string(),
			webserver: WebserverConfig::default(),
			stream: StreamConfig::default(),
			applications: Vec::new(),
			application_scanners: Vec::new(),
		}
	}
}

impl Config {
	fn load(path: &PathBuf) -> Result<Self, ()> {
		let contents = std::fs::read_to_string(path)
			.map_err(|e| tracing::error!("Failed to read configuration file {}: {e}", path.display()))?;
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
		.with(EnvFilter::try_from_env("MOONSHINE_LOG").unwrap_or_else(|_| EnvFilter::new("error")))
		.init();

	let mut config = Config::load(&args.config)?;
	tracing::debug!("Using configuration:\n{config:#?}");

	let scanned_applications = moonshine_apps::scan_applications(&config.application_scanners);
	tracing::debug!("Adding scanned applications:\n{scanned_applications:#?}");
	config.applications.extend(scanned_applications);
	moonshine_apps::resolve_missing_boxart(&mut config.applications);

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

	let (cert, pkey) = tls::load_or_create_certificate(&config.webserver)?;

	tracing::info!("Connecting to moonshine-backend...");
	let backend = backend_client::connect(BACKEND_CONNECT_RETRY_INTERVAL, BACKEND_CONNECT_MAX_ATTEMPTS).await?;
	tracing::info!("Connected to moonshine-backend.");

	let client_manager = ClientManager::new(cert.clone(), pkey.clone())?;

	let _rtsp_server = RtspServer::new(
		config.address.clone(),
		config.stream.port,
		config.stream.video.clone(),
		config.stream.audio.clone(),
		config.stream.control.clone(),
		backend.clone(),
		shutdown.clone(),
	);

	let _webserver = Webserver::new(
		config.name.clone(),
		config.address.clone(),
		config.stream.port,
		config.webserver.clone(),
		config.applications.clone(),
		client_manager.persistent_state().get_uuid()?.to_string(),
		cert,
		client_manager,
		backend,
		shutdown.clone(),
	)
	.await?;

	let _discovery = MdnsDiscovery::spawn(&config.address, config.webserver.port, &config.name);

	tracing::info!("Moonshine frontend is ready and waiting for connections.");

	shutdown.wait_shutdown_triggered().await;
	drop((_rtsp_server, _webserver, _discovery));

	let exit_code = shutdown.wait_shutdown_complete().await;
	tracing::debug!("Successfully waited for shutdown to complete.");
	std::process::exit(exit_code as i32);
}
