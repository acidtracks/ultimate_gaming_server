use std::sync::Arc;

use async_shutdown::ShutdownManager;
use tokio::sync::{broadcast, watch, Mutex};

use ugs_compositor::CompositorConfig;
use ugs_stream::audio::AudioStreamConfig;
use ugs_stream::audio::AudioStreamContext;
use ugs_stream::control::ControlStreamConfig;
use ugs_stream::video::VideoStreamConfig;
use ugs_stream::video::VideoStreamContext;
use crate::FrameStats;
use crate::InitializedSession;
use crate::SessionContext;
use crate::SessionKeyData;
use crate::SessionKeys;
use crate::SessionKeysSender;
use crate::SessionState;
use ugs_interop::shutdown::ShutdownReason;

const SESSION_SHUTDOWN_TIMEOUT_SECS: u64 = 10;

/// Errors returned by `SessionManager`'s public API.
///
/// Named explicitly (rather than a bare `()`) because these cross the D-Bus boundary between
/// `ugs-frontend` and `ugs-backend` as real `org.ugs.Backend.*` method errors
/// (see the `zbus::DBusError` derive below), where the caller needs to distinguish e.g. a
/// rejected state-machine transition from an actual launch failure. The `ZBus` variant is what a
/// `ugs-frontend` proxy call falls back to for any D-Bus-transport-level failure (the
/// connection itself, not a rejected call) — see its generated `From<zbus::Error>` impl.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.ugs.Backend")]
pub enum SessionError {
	/// No session exists for an operation that requires one.
	NoSession,
	/// `InitializeSession` was called while a session already exists.
	AlreadyInitialized,
	/// The session has already been launched.
	AlreadyLaunched,
	/// The session is already active (streams running).
	AlreadyActive,
	/// The session hasn't been launched yet.
	NotLaunched,
	/// Video and/or audio stream context hasn't been set yet (RTSP ANNOUNCE not received).
	MissingStreamContext,
	/// Launching the compositor/application failed.
	LaunchFailed,
	/// Starting the video/audio/control streams failed.
	StartFailed,
	/// Session shutdown did not complete within the timeout.
	ShutdownTimedOut,
	/// Internal error not otherwise represented (e.g. failed to create a shutdown token).
	Internal,
	/// D-Bus transport-level failure (connection lost, backend unreachable, ...).
	#[zbus(error)]
	ZBus(zbus::Error),
}

/// Re-exported so existing `session::manager::SessionShutdownReason` call sites keep working
/// unchanged — canonically defined in `ugs-interop` since `ugs-compositor` and `ugs-stream`
/// both need this vocabulary too, without depending on `ugs-backend`.
pub use ugs_interop::shutdown::SessionShutdownReason;

struct SessionManagerInner {
	/// Configuration for the compositor.
	compositor_config: CompositorConfig,

	/// Configuration for the video stream.
	video_config: VideoStreamConfig,

	/// Configuration for the audio stream.
	audio_config: AudioStreamConfig,

	/// Configuration for the control stream.
	control_config: ControlStreamConfig,

	/// Address to bind streams to.
	address: String,

	/// Time in seconds since last ping after which the stream closes.
	stream_timeout: u64,

	/// The currently active session, if any.
	session: Option<SessionState>,

	/// Shutdown manager for the active session, used to trigger session shutdown upon request.
	stop: ShutdownManager<SessionShutdownReason>,

	/// Sender for session keys, used to update keys from the webserver in different subsystems.
	///
	/// Subsystems that get updated are: video encoder, audio encoder and input handler.
	keys_tx: Option<SessionKeysSender>,

	/// Stream contexts received via RTSP ANNOUNCE, consumed by `start_session`.
	video_stream_context: Option<VideoStreamContext>,
	audio_stream_context: Option<AudioStreamContext>,

	/// Broadcast sender for per-frame encoding statistics.
	stats_tx: tokio::sync::broadcast::Sender<FrameStats>,

	/// Watchdog task for monitoring unexpected session shutdowns.
	stop_watcher: Option<tokio::task::JoinHandle<()>>,

	/// Notify to trigger the video pipeline start (used by bench / external callers).
	video_start_notify: Option<Arc<tokio::sync::Notify>>,

	/// Notify to trigger the audio pipeline start (used by bench / external callers).
	audio_start_notify: Option<Arc<tokio::sync::Notify>>,

	/// Shutdown manager for the entire application.
	shutdown: ShutdownManager<ShutdownReason>,

	/// Trigger token for the session manager's own shutdown trigger.
	///
	/// Used to trigger an application shutdown if the session manager stops unexpectedly.
	_trigger_token: async_shutdown::TriggerShutdownToken<ShutdownReason>,

	/// Delay token for the session manager's own shutdown trigger.
	///
	/// Used to delay shutdown until the session manager has cleaned up.
	_delay_token: async_shutdown::DelayShutdownToken<ShutdownReason>,
}

impl SessionManagerInner {
	fn reset_session(&mut self) {
		if let Some(handle) = self.stop_watcher.take() {
			handle.abort();
		}
		self.session = None;
		self.keys_tx = None;
		self.video_stream_context = None;
		self.audio_stream_context = None;
		self.video_start_notify = None;
		self.audio_start_notify = None;
		self.stop = ShutdownManager::new();
	}
}

impl Drop for SessionManagerInner {
	fn drop(&mut self) {
		if let Some(handle) = self.stop_watcher.take() {
			handle.abort();
		}
		if self.session.is_some() {
			tracing::debug!("Stopping active session before shutdown.");
			let _ = self.stop.trigger_shutdown(SessionShutdownReason::ManagerShutdown);
			// Wait until shutdown completed.
			if let Ok(handle) = tokio::runtime::Handle::try_current() {
				handle.block_on(self.stop.wait_shutdown_complete());
			}
		}
	}
}

#[derive(Clone)]
pub struct SessionManager {
	inner: Arc<Mutex<SessionManagerInner>>,
	stats_tx: broadcast::Sender<FrameStats>,
}

impl SessionManager {
	#[allow(clippy::too_many_arguments)]
	pub fn new(
		compositor_config: CompositorConfig,
		video_config: VideoStreamConfig,
		audio_config: AudioStreamConfig,
		control_config: ControlStreamConfig,
		address: String,
		stream_timeout: u64,
		shutdown: ShutdownManager<ShutdownReason>,
	) -> Result<Self, SessionError> {
		let trigger_token = shutdown.trigger_shutdown_token(ShutdownReason::SessionManagerShutdown);
		let delay_token = shutdown.delay_shutdown_token().map_err(|e| {
			tracing::error!("Failed to create delay shutdown token: {e:?}");
			SessionError::Internal
		})?;

		let inner = SessionManagerInner {
			compositor_config,
			video_config,
			audio_config,
			control_config,
			address,
			stream_timeout,
			session: None,
			stop: ShutdownManager::new(),
			keys_tx: None,
			video_stream_context: None,
			audio_stream_context: None,
			stats_tx: tokio::sync::broadcast::channel(256).0,
			stop_watcher: None,
			video_start_notify: None,
			audio_start_notify: None,
			shutdown: shutdown.clone(),
			_trigger_token: trigger_token,
			_delay_token: delay_token,
		};

		let stats_tx = inner.stats_tx.clone();
		let inner = Arc::new(Mutex::new(inner));

		Ok(Self { inner, stats_tx })
	}

	/// Returns a receiver for per-frame encoding statistics.
	///
	/// Call **before** `initialize_session()` to receive stats from the start.
	/// Multiple receivers can be created — each receives a copy of every message.
	pub fn bench_stats_receiver(&self) -> tokio::sync::broadcast::Receiver<FrameStats> {
		self.stats_tx.subscribe()
	}

	/// Trigger the video and audio pipelines to start encoding.
	///
	/// In the normal flow, this is triggered by the control stream when the
	/// client sends `StartB`. Call this from external callers (e.g. bench binary)
	/// that have no Moonlight client. Must be called after `start_session()`.
	pub async fn trigger_streams_start(&self) {
		let inner = self.inner.lock().await;
		if let Some(notify) = inner.video_start_notify.as_ref() {
			notify.notify_waiters();
		}
		if let Some(notify) = inner.audio_start_notify.as_ref() {
			notify.notify_waiters();
		}
	}

	/// Set the video and audio stream contexts after receiving RTSP ANNOUNCE.
	pub async fn set_stream_context(
		&self,
		video_stream_context: VideoStreamContext,
		audio_stream_context: AudioStreamContext,
	) -> Result<(), SessionError> {
		let mut guard = self.inner.lock().await;
		match guard.session.as_ref() {
			Some(SessionState::Launched(_)) => {
				tracing::debug!("Stream contexts received via RTSP ANNOUNCE.");
				guard.video_stream_context = Some(video_stream_context);
				guard.audio_stream_context = Some(audio_stream_context);
				Ok(())
			},
			Some(SessionState::Initialized(_)) => {
				tracing::warn!("SetStreamContext rejected: session not yet launched (Initialized state)");
				Err(SessionError::NotLaunched)
			},
			Some(SessionState::Active(_)) => {
				// Client is resuming an already-running session (reconnect). The video,
				// audio, and control streams are still running and re-learn the client's
				// address from its PINGs (with refreshed keys via `/resume`), so there is
				// nothing to rebuild — accept the re-ANNOUNCE without storing new contexts.
				tracing::info!("Resuming active session: accepting RTSP ANNOUNCE from reconnecting client.");
				Ok(())
			},
			None => {
				tracing::warn!("SetStreamContext rejected: no active session");
				Err(SessionError::NoSession)
			},
		}
	}

	/// Get the current session context if there is an active session; otherwise return `None`.
	pub async fn get_session_context(&self) -> Option<SessionContext> {
		let guard = self.inner.lock().await;
		guard.session.as_ref().map(|s| s.context().clone())
	}

	/// Snapshot the currently-active config sections, for reconfiguration diffing.
	pub async fn current_config(&self) -> crate::reconfigure::ReconfigurableConfig {
		let guard = self.inner.lock().await;
		crate::reconfigure::ReconfigurableConfig {
			address: guard.address.clone(),
			stream_timeout: guard.stream_timeout,
			compositor: guard.compositor_config.clone(),
			video: guard.video_config.clone(),
			audio: guard.audio_config.clone(),
			control: guard.control_config.clone(),
		}
	}

	/// Classify which action tier applying `candidate` would require, without applying
	/// anything -- the caller (over D-Bus, `ugs-frontend`) decides what to do with the result.
	pub async fn diff_config(
		&self,
		candidate: &crate::reconfigure::ReconfigurableConfig,
	) -> ugs_interop::reconfigure::ConfigDiff {
		let current = self.current_config().await;
		crate::reconfigure::diff(&current, candidate)
	}

	/// Replace the cached config sections with `candidate`, effective for the *next* session
	/// this manager initializes -- never anything already active. `initialize_session`/
	/// `launch_session` clone these fields fresh at that point (see their bodies); an
	/// in-progress session already holds its own copies of everything it needs and is
	/// completely unaffected by this call. That's what makes this safe to apply unconditionally
	/// regardless of diff tier: the only thing "restart required" actually means here is "if a
	/// session is currently active and you want *it* to reflect this change, end it and start a
	/// new one" -- never a `ugs-backend` process restart.
	pub async fn apply_config(&self, candidate: crate::reconfigure::ReconfigurableConfig) {
		let mut guard = self.inner.lock().await;
		guard.address = candidate.address;
		guard.stream_timeout = candidate.stream_timeout;
		guard.compositor_config = candidate.compositor;
		guard.video_config = candidate.video;
		guard.audio_config = candidate.audio;
		guard.control_config = candidate.control;
	}

	/// Initialize a new session with the provided context.
	///
	/// The session is not launched until `launch_session` is called.
	pub async fn initialize_session(&self, mut context: SessionContext) -> Result<(), SessionError> {
		let mut guard = self.inner.lock().await;

		if guard.session.is_some() || guard.keys_tx.is_some() {
			tracing::warn!("Session already initialized, rejecting InitializeSession command.");
			return Err(SessionError::AlreadyInitialized);
		}

		// Extract the raw keys from context and create the watch channel.
		let session_keys = match context.keys {
			SessionKeys::Keys(data) => data,
			SessionKeys::Rx(_) => {
				tracing::error!("Session keys already initialized as a watch receiver");
				return Err(SessionError::Internal);
			},
		};
		let (tx, rx) = watch::channel(session_keys);
		context.keys = SessionKeys::Rx(rx);

		let compositor_config = guard.compositor_config.clone();
		let video_config = guard.video_config.clone();
		let audio_config = guard.audio_config.clone();
		let control_config = guard.control_config.clone();
		let address = guard.address.clone();
		let stop = guard.stop.clone();
		let stats_tx = guard.stats_tx.clone();
		let session = InitializedSession::new(
			compositor_config,
			video_config,
			audio_config,
			control_config,
			address,
			context,
			stop,
			stats_tx,
		)
		.await
		.map_err(|()| SessionError::LaunchFailed)?;
		guard.session = Some(SessionState::Initialized(session));

		spawn_session_watchdog(&self.inner, &mut guard);
		tracing::info!("Session initialized successfully, waiting to be launched.");

		// Set the keys sender here so that it is not set if session initialization failed.
		guard.keys_tx = Some(tx);
		Ok(())
	}

	/// Launch the session by starting the compositor and application, but don't start streams until RTSP ANNOUNCE is received.
	pub async fn launch_session(&self) -> Result<(), SessionError> {
		let session = {
			let mut guard = self.inner.lock().await;
			match guard.session.take() {
				Some(SessionState::Initialized(session)) => session,
				Some(SessionState::Launched(launched)) => {
					guard.session = Some(SessionState::Launched(launched));
					tracing::warn!("LaunchSession rejected: session already launched");
					return Err(SessionError::AlreadyLaunched);
				},
				Some(SessionState::Active(active)) => {
					guard.session = Some(SessionState::Active(active));
					tracing::warn!("LaunchSession rejected: session already active");
					return Err(SessionError::AlreadyActive);
				},
				None => {
					tracing::warn!("LaunchSession rejected: no active session");
					return Err(SessionError::NoSession);
				},
			}
		};

		tracing::info!("Launching session (starting compositor and app).");
		match session.launch().await {
			Ok(launched) => {
				let mut guard = self.inner.lock().await;
				guard.session = Some(SessionState::Launched(launched));
				tracing::info!("Session launched successfully, waiting for RTSP ANNOUNCE.");
				Ok(())
			},
			Err(()) => {
				let mut guard = self.inner.lock().await;
				guard.reset_session();
				tracing::error!("Failed to launch session, waiting for new session.");
				Err(SessionError::LaunchFailed)
			},
		}
	}

	/// Start the video and audio streams.
	///
	/// Returns `Ok(())` only after all three streams (video, audio, control) are
	/// successfully constructed. Returns `Err(())` if any stream fails to initialize.
	pub async fn start_session(&self) -> Result<(), SessionError> {
		let (launched, video_stream_context, audio_stream_context, stop) = {
			let mut guard = self.inner.lock().await;
			let video_stream_context = guard.video_stream_context.take();
			let audio_stream_context = guard.audio_stream_context.take();
			match guard.session.take() {
				Some(SessionState::Launched(launched)) => {
					(launched, video_stream_context, audio_stream_context, guard.stop.clone())
				},
				Some(SessionState::Initialized(session)) => {
					guard.session = Some(SessionState::Initialized(session));
					tracing::warn!("StartSession rejected: session not yet launched");
					return Err(SessionError::NotLaunched);
				},
				Some(SessionState::Active(active)) => {
					// Resume (reconnect): the streams are already running, so PLAY is a
					// no-op — the client picks up the existing streams once it PINGs.
					// The reconnecting client is a fresh Moonlight session that expects
					// frame numbers to start at 1, so reset the video frame counters and
					// force an IDR; otherwise it sees the running counter as a huge frame
					// gap and reports a poor connection.
					active.reset_video_stream();
					guard.session = Some(SessionState::Active(active));
					tracing::info!(
						"Resuming active session: resetting video frame counter and treating PLAY as no-op."
					);
					return Ok(());
				},
				None => {
					tracing::warn!("StartSession rejected: no active session");
					return Err(SessionError::NoSession);
				},
			}
		};

		let video_stream_context = video_stream_context.ok_or_else(|| {
			tracing::error!("VideoStreamContext not set");
			SessionError::MissingStreamContext
		})?;
		let audio_stream_context = audio_stream_context.ok_or_else(|| {
			tracing::error!("AudioStreamContext not set");
			SessionError::MissingStreamContext
		})?;

		tracing::info!("Starting session streams.");
		let mut guard = self.inner.lock().await;
		let video_config = guard.video_config.clone();
		let stream_timeout = guard.stream_timeout;
		match launched.start(
			video_config,
			stream_timeout,
			video_stream_context,
			audio_stream_context,
			stop,
		) {
			Ok((active, video_notify, audio_notify)) => {
				guard.session = Some(SessionState::Active(active));
				guard.video_start_notify = Some(video_notify);
				guard.audio_start_notify = Some(audio_notify);
				tracing::info!("Session streams started successfully.");
				Ok(())
			},
			Err(()) => {
				guard.reset_session();
				tracing::error!("Failed to start session streams.");
				Err(SessionError::StartFailed)
			},
		}
	}

	/// Stop the session and return to Uninitialized state.
	pub async fn stop_session(&self) -> Result<(), SessionError> {
		let (stop, shutdown) = {
			let mut guard = self.inner.lock().await;
			match guard.session {
				Some(_) => {},
				None => return Ok(()),
			}
			let stop = guard.stop.clone();
			let shutdown = guard.shutdown.clone();

			// Drop session first, which drops the Application.
			guard.reset_session();
			(stop, shutdown)
		};

		// Then trigger shutdown of the compositor & streams.
		let _ = stop.trigger_shutdown(SessionShutdownReason::UserStopped);

		wait_for_session_shutdown(&stop, &shutdown, SESSION_SHUTDOWN_TIMEOUT_SECS).await?;
		tracing::info!("Session stopped by user, waiting for new session.");
		Ok(())
	}

	/// Update the session keys for the active session.
	pub async fn update_keys(&self, keys: SessionKeyData) -> Result<(), SessionError> {
		let guard = self.inner.lock().await;

		if guard.session.is_none() {
			tracing::warn!("No active session to update keys for.");
			return Err(SessionError::NoSession);
		}

		if let Some(keys_tx) = &guard.keys_tx {
			keys_tx.send_replace(keys);
		} else {
			tracing::warn!("No active session to update keys for.");
		}

		Ok(())
	}
}

/// Spawn a watchdog task to monitor the session for unexpected shutdowns.
fn spawn_session_watchdog(inner: &Arc<Mutex<SessionManagerInner>>, guard: &mut SessionManagerInner) {
	if guard.stop_watcher.is_some() {
		tracing::error!("Session watchdog already running, not spawning another.");
		return;
	}

	let inner = inner.clone();
	let stop = guard.stop.clone();
	let shutdown = guard.shutdown.clone();
	let handle = tokio::spawn(async move {
		tokio::select! {
			reason = stop.wait_shutdown_triggered() => {
				if reason == SessionShutdownReason::UserStopped {
					tracing::info!("Session shutdown requested by user.");
				} else {
					tracing::warn!("Session stopped unexpectedly (reason: {reason:?}), waiting for new session.");
				}
			},
			_ = shutdown.wait_shutdown_triggered() => {
				tracing::debug!("Global shutdown triggered, stopping active session.");
				let _ = stop.trigger_shutdown(SessionShutdownReason::ManagerShutdown);
			},
		}

		// First drop the session so that the application exits as soon as possible.
		{
			inner.lock().await.reset_session();
		}

		// Then wait for the session to shut down.
		stop.wait_shutdown_complete().await;
	});
	guard.stop_watcher = Some(handle);
}

/// Wait for the session to shut down within the given timeout.
///
/// If the session does not shut down in time, triggers a global application
/// shutdown to prevent orphaned tasks and resource leaks.
async fn wait_for_session_shutdown(
	stop: &ShutdownManager<SessionShutdownReason>,
	shutdown: &ShutdownManager<ShutdownReason>,
	timeout_secs: u64,
) -> Result<(), SessionError> {
	match tokio::time::timeout(
		std::time::Duration::from_secs(timeout_secs),
		stop.wait_shutdown_complete(),
	)
	.await
	{
		Ok(_) => Ok(()),
		Err(_) => {
			tracing::error!("Session shutdown timed out after {timeout_secs}s — triggering application shutdown.");
			let _ = shutdown.trigger_shutdown(ShutdownReason::SessionManagerShutdown);
			Err(SessionError::ShutdownTimedOut)
		},
	}
}
