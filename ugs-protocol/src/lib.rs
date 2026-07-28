//! GameStream/NVHTTP protocol semantics: pairing, the HTTP(S) API surface (serverinfo, applist,
//! appasset, launch/resume/cancel, the config reconfiguration endpoints), RTSP session
//! negotiation, the TLS client-certificate policy Moonlight/Sunshine clients expect, and mDNS
//! advertisement. Also the composition root for the `ugs-frontend` binary (`src/bin/`), which
//! wires all of the above together -- `ugs-frontend` itself is a *different* crate, the admin
//! web UI.
//!
//! Depends on `ugs-webserver` for generic HTTP(S) transport (implements its `HttpHandler`
//! trait) and `ugs-config` for the config.toml read/write primitive -- never the other
//! direction. Depends on `ugs-backend` for the D-Bus proxy to the streaming engine and the
//! wire DTOs every endpoint here builds responses from.

#![allow(clippy::result_unit_err)]

pub mod backend_client;
pub mod clients;
pub mod discovery;
pub mod rtsp;
pub mod service;
pub mod state;
pub mod tls;
pub mod tls_bootstrap;
