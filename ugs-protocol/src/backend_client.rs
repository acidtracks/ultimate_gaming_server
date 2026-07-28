//! D-Bus client stub for `org.ugs.Backend`, generated from the same interface shape
//! `ugs-backend` exposes (see `ugs_backend::dbus`).

use ugs_backend::dbus::{AudioStreamContextDto, OBJECT_PATH, SERVICE_NAME};
use ugs_backend::dbus::{ConfigDiffDto, ReconfigurableConfigDto};
use ugs_backend::dbus::{SessionContextDto, SessionKeyDataDto, VideoStreamContextDto};

#[zbus::proxy(
	interface = "org.ugs.Backend",
	default_service = "org.ugs.Backend",
	default_path = "/org/ugs/Backend"
)]
pub trait Backend {
	/// Whether the backend's GPU supports HDR-capable render formats.
	async fn get_capabilities(&self) -> zbus::Result<bool>;

	async fn initialize_session(&self, context: SessionContextDto) -> zbus::Result<()>;

	async fn launch_session(&self) -> zbus::Result<()>;

	async fn set_stream_context(&self, video: VideoStreamContextDto, audio: AudioStreamContextDto) -> zbus::Result<()>;

	async fn start_session(&self) -> zbus::Result<()>;

	async fn stop_session(&self) -> zbus::Result<()>;

	async fn update_keys(&self, keys: SessionKeyDataDto) -> zbus::Result<()>;

	/// Returns `(true, context)` if a session exists, or `(false, _)` otherwise — see
	/// `ugs_backend::dbus`'s `get_session_context` docs for why there's a leading `bool`.
	async fn get_session_context(&self) -> zbus::Result<(bool, SessionContextDto)>;

	/// Classify which action tier applying `candidate` would require, without applying
	/// anything. Returns `(diff, outcome)` -- see `ugs_backend::dbus`'s `reconfigure` docs.
	/// `outcome` is `ugs_interop::reconfigure::ReconfigureOutcome`'s wire representation: 0 =
	/// `AppliedHot`, 1 = `EncoderRebuilt`, 2 = `SessionRestartRequired`.
	async fn reconfigure(&self, candidate: ReconfigurableConfigDto) -> zbus::Result<(ConfigDiffDto, u8)>;

	/// Actually apply `candidate`, effective for the next session this backend launches --
	/// never anything already active. See `ugs_backend::dbus`'s `apply_reconfigure` docs.
	async fn apply_reconfigure(&self, candidate: ReconfigurableConfigDto) -> zbus::Result<()>;
}

/// Connect to the backend's D-Bus service on the session bus.
///
/// Retries with backoff since the backend may still be starting up its GPU/compositor probe when
/// the frontend comes up (see the `ugs-frontend@.service` unit's `After=`/`Wants=` on
/// `ugs-backend@.service`, which orders startup but doesn't guarantee the D-Bus name is
/// already registered by the time systemd considers the backend unit "started").
pub async fn connect(retry_interval: std::time::Duration, max_attempts: u32) -> Result<BackendProxy<'static>, ()> {
	let connection = zbus::Connection::session()
		.await
		.map_err(|e| tracing::error!("Failed to connect to D-Bus session bus: {e}"))?;

	let mut attempt = 0;
	loop {
		attempt += 1;
		match BackendProxy::new(&connection).await {
			Ok(proxy) => return Ok(proxy),
			Err(e) if attempt >= max_attempts => {
				tracing::error!("Failed to reach {SERVICE_NAME} at {OBJECT_PATH} after {attempt} attempts: {e}");
				return Err(());
			},
			Err(e) => {
				tracing::warn!(
					"Backend not reachable yet ({e}), retrying in {:?} (attempt {attempt}/{max_attempts})",
					retry_interval
				);
				tokio::time::sleep(retry_interval).await;
			},
		}
	}
}
