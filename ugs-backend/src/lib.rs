// TODO: Remove this when a proper error type is implemented for all functions that return `Result<(), ()>`.
#![allow(clippy::result_unit_err)]

pub mod dbus;

/// Re-exported so existing `ugs_backend::ShutdownReason` call sites keep working unchanged —
/// canonically defined in `ugs-interop` since `ugs-session` needs it too, without depending
/// on `ugs-backend`.
pub use ugs_interop::shutdown::ShutdownReason;
