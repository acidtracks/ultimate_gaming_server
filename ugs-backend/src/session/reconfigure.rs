//! Config-change classification against the currently-active `SessionManager` state.
//!
//! See `ugs_interop::reconfigure` for the `ConfigDiff`/`ReconfigureOutcome` types this
//! module produces. Classification is section-granularity only (see that module's doc) --
//! comparing whole sections via `PartialEq` rather than tracking individual fields.

use ugs_interop::reconfigure::ConfigDiff;

use crate::session::compositor::CompositorConfig;
use crate::session::stream::audio::AudioStreamConfig;
use crate::session::stream::control::ControlStreamConfig;
use crate::session::stream::video::VideoStreamConfig;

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
mod tests {
	use super::*;

	fn base_config() -> ReconfigurableConfig {
		ReconfigurableConfig {
			address: "0.0.0.0".to_string(),
			stream_timeout: 60,
			compositor: CompositorConfig::default(),
			video: VideoStreamConfig::default(),
			audio: AudioStreamConfig::default(),
			control: ControlStreamConfig::default(),
		}
	}

	#[test]
	fn identical_configs_are_unchanged() {
		let current = base_config();
		let candidate = base_config();
		assert!(diff(&current, &candidate).is_unchanged());
	}

	#[test]
	fn compositor_hdr_change_is_compositor_changed() {
		let current = base_config();
		let mut candidate = base_config();
		candidate.compositor.hdr = !candidate.compositor.hdr;

		let result = diff(&current, &candidate);
		assert!(result.compositor_changed);
		assert!(!result.stream_changed);
	}

	#[test]
	fn video_encoder_backend_change_is_stream_changed() {
		let current = base_config();
		let mut candidate = base_config();
		candidate.video.encoder = ugs_encoders::VideoEncoderBackend::Vulkan;

		let result = diff(&current, &candidate);
		assert!(!result.compositor_changed);
		assert!(result.stream_changed);
	}

	#[test]
	fn address_change_is_stream_changed() {
		let current = base_config();
		let mut candidate = base_config();
		candidate.address = "127.0.0.1".to_string();

		let result = diff(&current, &candidate);
		assert!(result.stream_changed);
	}

	#[test]
	fn changing_both_sections_reports_both() {
		let current = base_config();
		let mut candidate = base_config();
		candidate.compositor.hdr = !candidate.compositor.hdr;
		candidate.address = "127.0.0.1".to_string();

		let result = diff(&current, &candidate);
		assert!(result.compositor_changed);
		assert!(result.stream_changed);
	}
}
