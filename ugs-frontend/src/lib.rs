//! Composition root for the GameStream network-facing service: wires `ugs-protocol`'s
//! `GameStreamService` and `RtspServer` to `ugs-webserver`'s transport, plus the two
//! subsystems that have no other natural home -- mDNS advertisement and the one-time
//! self-signed TLS certificate bootstrap.

// TODO: Remove this when a proper error type is implemented for all functions that return `Result<(), ()>`.
#![allow(clippy::result_unit_err)]

pub mod discovery;
pub mod tls;
