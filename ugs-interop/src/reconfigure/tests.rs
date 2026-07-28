use super::*;

#[test]
fn unchanged_diff_is_applied_hot() {
	let diff = ConfigDiff::default();
	assert!(diff.is_unchanged());
	assert_eq!(diff.outcome(), ReconfigureOutcome::AppliedHot);
}

#[test]
fn stream_only_change_is_encoder_rebuilt() {
	let diff = ConfigDiff {
		stream_changed: true,
		compositor_changed: false,
	};
	assert!(!diff.is_unchanged());
	assert_eq!(diff.outcome(), ReconfigureOutcome::EncoderRebuilt);
}

#[test]
fn compositor_change_is_session_restart_required() {
	let diff = ConfigDiff {
		stream_changed: false,
		compositor_changed: true,
	};
	assert_eq!(diff.outcome(), ReconfigureOutcome::SessionRestartRequired);
}

#[test]
fn compositor_change_wins_over_stream_change() {
	let diff = ConfigDiff {
		stream_changed: true,
		compositor_changed: true,
	};
	assert_eq!(diff.outcome(), ReconfigureOutcome::SessionRestartRequired);
}
