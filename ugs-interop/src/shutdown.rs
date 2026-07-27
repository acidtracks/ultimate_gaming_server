//! Shutdown-reason vocabulary shared by the compositor, stream, session
//! orchestration, and backend/frontend composition-root crates. Plain,
//! dependency-free enums — every component that can trigger a shutdown
//! reports why using one of these variants, regardless of which crate it
//! lives in.

/// Reasons a single session (compositor + streams + launched application) shuts down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionShutdownReason {
	/// Session manager is shutting down.
	ManagerShutdown,
	/// The session was stopped by the user.
	UserStopped,
	/// The launched application exited.
	ApplicationStopped,
	/// Video packet handler stopped unexpectedly.
	VideoPacketHandlerStopped,
	/// Video encoder stopped unexpectedly.
	VideoEncoderStopped,
	/// Audio packet handler stopped unexpectedly.
	AudioPacketHandlerStopped,
	/// PulseAudio server stopped unexpectedly.
	PulseServerStopped,
	/// Audio encoder stopped unexpectedly.
	AudioEncoderStopped,
	/// Control stream stopped unexpectedly.
	ControlStreamStopped,
	/// Input handler stopped unexpectedly.
	InputHandlerStopped,
	/// Compositor stopped unexpectedly.
	CompositorStopped,
}

/// Reasons for initiating a whole-process (backend or frontend binary) shutdown.
///
/// Used as the type parameter for `ShutdownManager<ShutdownReason>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownReason {
	/// Application quit signal (Ctrl+C or SIGTERM).
	AppQuit = 1,
	/// HTTP webserver is shutting down.
	HttpShutdown = 2,
	/// HTTPS webserver is shutting down.
	HttpsShutdown = 3,
	/// RTSP server is shutting down.
	RtspShutdown = 4,
	/// Session manager guard token (trigger_shutdown_token, not a shutdown trigger).
	SessionManagerShutdown = 5,
}
