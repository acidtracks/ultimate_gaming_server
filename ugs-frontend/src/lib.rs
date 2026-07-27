// TODO: Remove this when a proper error type is implemented for all functions that return `Result<(), ()>`.
#![allow(clippy::result_unit_err)]

pub mod backend_client;
pub mod clients;
pub mod config_file;
pub mod discovery;
pub mod rtsp;
pub(crate) mod state;
pub mod tls;
pub mod webserver;
