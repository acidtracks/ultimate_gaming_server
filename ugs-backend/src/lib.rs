//! `ugs-backend` — the streaming engine's composition root and D-Bus service boundary.
//!
//! Wires `ugs-compositor`, `ugs-session`, and `ugs-stream` together and exposes them as
//! `org.ugs.Backend` on the session bus for `ugs-frontend` to drive. Owns no compositor/session/
//! stream logic itself -- see those crates for that.

// TODO: Remove this when a proper error type is implemented for all functions that return `Result<(), ()>`.
#![allow(clippy::result_unit_err)]

pub mod dbus;

/// Re-exported so existing `ugs_backend::ShutdownReason` call sites keep working unchanged —
/// canonically defined in `ugs-interop` since `ugs-session` needs it too, without depending
/// on `ugs-backend`.
pub use ugs_interop::shutdown::ShutdownReason;
