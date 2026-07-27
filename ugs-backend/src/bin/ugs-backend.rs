//! `ugs-backend` — the streaming engine service.
//!
//! Owns the compositor, session state machine, and video/audio/control pipelines. Exposes
//! `org.moonshine.Backend` on the D-Bus session bus for `ugs-frontend` to drive.

use std::io::IsTerminal;
use std::path::PathBuf;

use async_shutdown::ShutdownManager;
use clap::Parser;
use serde::Deserialize;
use tokio::signal::unix::{signal, SignalKind};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

use ugs_backend::dbus::{BackendService, OBJECT_PATH, SERVICE_NAME};
use ugs_backend::session::compositor::CompositorConfig;
use ugs_backend::session::manager::SessionManager;
use ugs_backend::session::stream::StreamConfig;
use ugs_backend::ShutdownReason;

#[derive(Parser, Debug)]
#[clap(version)]
struct Args {
	/// Path to the configuration file (shared with `ugs-frontend` — each service reads
	/// only the sections it needs and ignores the rest).
	config: PathBuf,
}

/// Backend-relevant slice of the shared `config.toml`.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
struct Config {
	/// Address to bind streams to.
	address: String,
	/// Stream port + video/audio/control stream configuration, and the idle timeout.
	stream: StreamConfig,
	/// Compositor configuration.
	compositor: CompositorConfig,
}

impl Default for Config {
	fn default() -> Self {
		Self {
			address: "0.0.0.0".to_string(),
			stream: StreamConfig::default(),
			compositor: CompositorConfig::default(),
		}
	}
}

/// Read `path`, falling back to `<path>.bak` if the primary file is missing, unreadable, or
/// isn't valid TOML at all (e.g. a write from `ugs-frontend`'s reconfiguration HTTP flow that
/// was interrupted before its atomic rename could apply). See
/// `ugs_frontend::config_file`'s module docs -- that's the only writer of this shared file, but
/// both readers need this same fallback since neither owns it.
fn read_config_with_fallback(path: &PathBuf) -> Result<String, ()> {
	match std::fs::read_to_string(path) {
		Ok(contents) if toml::from_str::<toml::Value>(&contents).is_ok() => return Ok(contents),
		Ok(_) => tracing::error!(
			"{} exists but is not valid TOML, falling back to backup",
			path.display()
		),
		Err(e) => tracing::error!("Failed to read {}: {e}, falling back to backup", path.display()),
	}
	let mut backup = path.as_os_str().to_owned();
	backup.push(".bak");
	let backup = PathBuf::from(backup);
	std::fs::read_to_string(&backup).map_err(|e| tracing::error!("Failed to read backup {}: {e}", backup.display()))
}

impl Config {
	fn load(path: &PathBuf) -> Result<Self, ()> {
		let contents = read_config_with_fallback(path)?;
		toml::from_str(&contents).map_err(|e| tracing::error!("Failed to parse configuration file: {e}"))
	}
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), ()> {
	let args = Args::parse();

	tracing_subscriber::registry()
		.with(tracing_subscriber::fmt::layer().with_ansi(std::io::stdout().is_terminal()))
		.with(EnvFilter::try_from_env("MOONSHINE_LOG").unwrap_or_else(|_| EnvFilter::new("error")))
		.init();

	let config = Config::load(&args.config)?;
	tracing::debug!("Using configuration:\n{config:#?}");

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

	let session_manager = SessionManager::new(
		config.compositor.clone(),
		config.stream.video.clone(),
		config.stream.audio.clone(),
		config.stream.control.clone(),
		config.address.clone(),
		config.stream.timeout,
		shutdown.clone(),
	)
	.map_err(|e| tracing::error!("Failed to create session manager: {e}"))?;

	let service = BackendService::new(session_manager, config.compositor.clone());

	let _connection = zbus::connection::Builder::session()
		.map_err(|e| tracing::error!("Failed to connect to D-Bus session bus: {e}"))?
		.name(SERVICE_NAME)
		.map_err(|e| tracing::error!("Failed to request D-Bus name {SERVICE_NAME}: {e}"))?
		.serve_at(OBJECT_PATH, service)
		.map_err(|e| tracing::error!("Failed to register {SERVICE_NAME} at {OBJECT_PATH}: {e}"))?
		.build()
		.await
		.map_err(|e| tracing::error!("Failed to build D-Bus connection: {e}"))?;

	tracing::info!("Backend ready, serving {SERVICE_NAME} at {OBJECT_PATH}.");

	shutdown.wait_shutdown_triggered().await;

	let exit_code = shutdown.wait_shutdown_complete().await;
	tracing::debug!("Successfully waited for shutdown to complete.");
	std::process::exit(exit_code as i32);
}
