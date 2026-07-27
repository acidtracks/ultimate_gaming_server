//! Config-change classification: what action is needed to apply a candidate
//! config change to an already-running backend.
//!
//! Section-granularity only for this first landing: if any field within a
//! section differs, the whole section is reported as changed. Nothing today
//! supports true in-place ("hot") reconfiguration -- every change needs at
//! least a session restart -- so `ReconfigureOutcome::AppliedHot` currently
//! goes unused; it exists so finer-grained reconfiguration can be added
//! later without another wire-contract change.

/// Which config sections differ between the currently-active config and a
/// candidate new one, compared independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConfigDiff {
	/// Any `stream.*` field (video/audio/control/port/timeout) differs.
	pub stream_changed: bool,
	/// Any `compositor.*` field differs.
	pub compositor_changed: bool,
}

impl ConfigDiff {
	/// True if no tracked section differs.
	pub fn is_unchanged(self) -> bool {
		!self.stream_changed && !self.compositor_changed
	}

	/// Classify the most severe action tier this diff requires. If multiple
	/// sections changed, the most severe wins -- never apply a weaker action
	/// than what's actually needed.
	pub fn outcome(self) -> ReconfigureOutcome {
		if self.compositor_changed {
			ReconfigureOutcome::SessionRestartRequired
		} else if self.stream_changed {
			ReconfigureOutcome::EncoderRebuilt
		} else {
			ReconfigureOutcome::AppliedHot
		}
	}
}

/// What actually happened (or needs to happen) in response to a `ConfigDiff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconfigureOutcome {
	/// Applied without any visible interruption. Unused today -- see the
	/// module doc.
	AppliedHot,
	/// The video/audio/control pipelines need to be rebuilt. Achieved today
	/// by restarting the active session (no in-place pipeline swap exists
	/// yet) -- the compositor/game process itself is not affected.
	EncoderRebuilt,
	/// The whole session (compositor + game process + pipelines) must be
	/// restarted.
	SessionRestartRequired,
}

#[cfg(test)]
mod tests {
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
}
