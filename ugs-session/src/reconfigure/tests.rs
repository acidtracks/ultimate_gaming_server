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
