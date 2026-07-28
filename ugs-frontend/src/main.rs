//! `ugs-admin` — the web administration UI: dashboard, game-library management, paired-device
//! management, and basic server identity settings. Plain HTTP only (LAN-only tool, no TLS
//! bootstrap) with a single admin password (argon2-hashed, stored in the shared `config.toml`'s
//! `[admin]` section) and in-memory session cookies.
//!
//! Talks to `ugs-backend` over the same `org.ugs.Backend` D-Bus interface `ugs-frontend`
//! (the GameStream service, in `ugs-protocol`) uses, and reads/writes `state.toml`
//! (paired-client records) and the application list directly on disk -- see `ugs-config`'s
//! atomic-write primitive, same one every other writer of these shared files uses.

mod auth;
mod config;
mod gamestream_client;
mod handler;

use std::io::IsTerminal;
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_shutdown::ShutdownManager;
use clap::{Parser, Subcommand};
use tokio::signal::unix::{signal, SignalKind};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

use ugs_backend::ShutdownReason;
use ugs_protocol::backend_client;
use ugs_protocol::state::PersistentState;

use handler::AdminService;

/// How long to wait between retries while the backend's D-Bus name isn't reachable yet.
const BACKEND_CONNECT_RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Give the backend up to a minute to finish its GPU/compositor probe on startup.
const BACKEND_CONNECT_MAX_ATTEMPTS: u32 = 60;

#[derive(Parser, Debug)]
#[clap(version)]
struct Args {
	/// Path to the configuration file (shared with `ugs-backend`/`ugs-frontend` -- this
	/// service reads/writes only the sections it needs).
	config: PathBuf,

	#[command(subcommand)]
	command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
	/// Set (or change) the admin password, then exit without starting the server.
	SetPassword,
}

fn set_password(config_path: &Path) -> Result<(), ()> {
	// Non-interactive escape hatch for scripted/first-boot provisioning (no controlling
	// terminal available, e.g. run from a deploy script) -- interactive entry below is the
	// normal path for an admin changing their own password later.
	let password = if let Ok(password) = std::env::var("UGS_ADMIN_PASSWORD") {
		password
	} else {
		let password = rpassword::prompt_password("Nouveau mot de passe admin : ")
			.map_err(|e| eprintln!("Failed to read password: {e}"))?;
		let confirm =
			rpassword::prompt_password("Confirmer : ").map_err(|e| eprintln!("Failed to read password: {e}"))?;
		if password != confirm {
			eprintln!("Passwords did not match.");
			return Err(());
		}
		password
	};
	if password.is_empty() {
		eprintln!("Password cannot be empty.");
		return Err(());
	}

	let hash = auth::hash_password(&password).map_err(|e| eprintln!("{e}"))?;
	config::save_admin_password_hash(config_path, &hash).map_err(|e| eprintln!("{e}"))?;
	println!("Admin password updated.");
	Ok(())
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), ()> {
	let args = Args::parse();

	if matches!(args.command, Some(Command::SetPassword)) {
		return set_password(&args.config);
	}

	tracing_subscriber::registry()
		.with(tracing_subscriber::fmt::layer().with_ansi(std::io::stdout().is_terminal()))
		.with(EnvFilter::try_from_env("UGS_LOG").unwrap_or_else(|_| EnvFilter::new("error")))
		.init();

	let server_config = config::load(&args.config).map_err(|e| tracing::error!("{e}"))?;
	if server_config.admin.password_hash.is_none() {
		tracing::error!(
			"No admin password configured yet. Run `ugs-admin {} set-password` first.",
			args.config.display()
		);
		return Err(());
	}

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

	tracing::info!("Connecting to ugs-backend...");
	let backend = backend_client::connect(BACKEND_CONNECT_RETRY_INTERVAL, BACKEND_CONNECT_MAX_ATTEMPTS).await?;
	tracing::info!("Connected to ugs-backend.");

	let persistent_state = PersistentState::new()?;

	let service = Arc::new(AdminService::new(args.config.clone(), backend, persistent_state));

	let address = (server_config.address.as_str(), server_config.admin.port)
		.to_socket_addrs()
		.map_err(|e| tracing::error!("Failed to resolve admin listen address: {e}"))?
		.next()
		.ok_or_else(|| tracing::error!("Failed to resolve admin listen address"))?;
	ugs_webserver::serve_http(address, service, shutdown.clone(), ShutdownReason::HttpShutdown);

	tracing::info!("Ultimate Gaming Server admin UI listening on http://{address}");

	shutdown.wait_shutdown_triggered().await;
	let exit_code = shutdown.wait_shutdown_complete().await;
	tracing::debug!("Successfully waited for shutdown to complete.");
	std::process::exit(exit_code as i32);
}
