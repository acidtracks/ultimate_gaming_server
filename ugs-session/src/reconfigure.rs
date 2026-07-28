//! Config-change classification against the currently-active `SessionManager` state.
//!
//! See `ugs_interop::reconfigure` for the `ConfigDiff`/`ReconfigureOutcome` types this
//! module produces. Classification is section-granularity only (see that module's doc) --
//! comparing whole sections via `PartialEq` rather than tracking individual fields.

use ugs_interop::reconfigure::ConfigDiff;

use ugs_compositor::CompositorConfig;
use ugs_stream::audio::AudioStreamConfig;
use ugs_stream::control::ControlStreamConfig;
use ugs_stream::video::VideoStreamConfig;

/// The full set of config sections a `SessionManager` holds, snapshotted for comparison.
#[derive(Clone, Debug, PartialEq)]
pub struct ReconfigurableConfig {
	pub address: String,
	pub stream_timeout: u64,
	pub compositor: CompositorConfig,
	pub video: VideoStreamConfig,
	pub audio: AudioStreamConfig,
	pub control: ControlStreamConfig,
}

/// Classify which sections differ between the currently-active config and a candidate one.
pub fn diff(current: &ReconfigurableConfig, candidate: &ReconfigurableConfig) -> ConfigDiff {
	ConfigDiff {
		compositor_changed: current.compositor != candidate.compositor,
		stream_changed: current.address != candidate.address
			|| current.stream_timeout != candidate.stream_timeout
			|| current.video != candidate.video
			|| current.audio != candidate.audio
			|| current.control != candidate.control,
	}
}

#[cfg(test)]
#[path = "tests/reconfigure.rs"]
mod tests;
