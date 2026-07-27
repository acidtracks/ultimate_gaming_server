//! Frame export types for the compositor-to-encoder pipeline.
//!
//! These types are canonically defined in `ugs-encoders` (consumed across the
//! future frontend/backend process boundary); re-exported here so existing call sites
//! keep working unchanged.

pub(crate) use ugs_encoders::frame::{ExportedFrame, ExportedPlane, FrameColorSpace, HdrMetadata, HdrModeState};
