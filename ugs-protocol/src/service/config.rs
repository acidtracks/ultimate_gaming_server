//! `POST /config/preview` and `POST /config/confirm` -- the reconfiguration HTTP flow.
//!
//! Both accept a JSON body deserializing into `ugs_backend::dbus::ReconfigurableConfigDto` (the
//! same wire type the D-Bus `reconfigure()` RPC uses -- see that method's docs). `preview`
//! classifies the change against the backend's currently-active config without persisting
//! anything, returning a `token` (a SHA-256 fingerprint of the exact candidate submitted).
//! `confirm` requires that same token back: the server recomputes it from the confirm request's
//! own body and rejects a mismatch, so a client can't confirm a config it never previewed
//! (e.g. a stale form submission) without this needing any server-side session state. On a
//! match, it persists the candidate into `config.toml` atomically (see `ugs_config`)
//! and re-classifies against the backend at that point -- never trusting the preview's diff,
//! since the currently-active config may have changed in between.
//!
//! Gated behind the same paired-client check as `/launch`/`/applist` (see `serve()`'s dispatch)
//! -- there is no separate "admin" auth tier in this codebase, so a paired Moonlight client is
//! the only authentication concept available today. That's a real limitation for a
//! config-mutation endpoint, not a deliberate design choice; worth revisiting if this grows
//! beyond a first landing.

use std::collections::HashMap;

use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::Bytes, Request, Response, StatusCode};
use serde::Serialize;
use sha2::{Digest, Sha256};

use ugs_backend::dbus::ReconfigurableConfigDto;
use ugs_webserver::bad_request;

use super::GameStreamService;

/// Hard cap on the request body size, well above any real config but small enough to reject
/// a garbage/oversized request cheaply.
const MAX_BODY_BYTES: usize = 16 * 1024;

#[derive(Serialize)]
struct ReconfigureResponse {
	stream_changed: bool,
	compositor_changed: bool,
	/// `ugs_interop::reconfigure::ReconfigureOutcome`'s wire representation: 0 = `AppliedHot`,
	/// 1 = `EncoderRebuilt`, 2 = `SessionRestartRequired`.
	outcome: u8,
	/// Present on `/config/preview`'s response only; omitted (via `skip_serializing_if`) on
	/// `/config/confirm`'s, which has nothing left to confirm.
	#[serde(skip_serializing_if = "Option::is_none")]
	token: Option<String>,
}

fn token_for(candidate: &ReconfigurableConfigDto) -> Result<String, String> {
	let canonical = serde_json::to_vec(candidate).map_err(|e| format!("Failed to serialize candidate config: {e}"))?;
	let mut hasher = Sha256::new();
	hasher.update(&canonical);
	Ok(hex::encode(hasher.finalize()))
}

async fn read_json_body(request: Request<hyper::body::Incoming>) -> Result<ReconfigurableConfigDto, String> {
	let body = Limited::new(request.into_body(), MAX_BODY_BYTES)
		.collect()
		.await
		.map_err(|e| format!("Failed to read request body: {e}"))?
		.to_bytes();
	serde_json::from_slice(&body).map_err(|e| format!("Invalid JSON body: {e}"))
}

fn json_response(value: &ReconfigureResponse) -> Response<Full<Bytes>> {
	let bytes = match serde_json::to_vec(value) {
		Ok(bytes) => bytes,
		Err(e) => return bad_request(format!("Failed to serialize response: {e}")),
	};
	Response::builder()
		.status(StatusCode::OK)
		.header("content-type", "application/json")
		.body(Full::new(Bytes::from(bytes)))
		.unwrap_or_else(|_| bad_request("Failed to build response.".to_string()))
}

impl GameStreamService {
	pub(super) async fn config_preview(&self, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
		let candidate = match read_json_body(request).await {
			Ok(candidate) => candidate,
			Err(e) => return bad_request(e),
		};

		let (diff, outcome) = match self.backend.reconfigure(candidate.clone()).await {
			Ok(result) => result,
			Err(e) => {
				tracing::warn!("reconfigure() (preview) failed: {e}");
				return bad_request("Failed to compute config diff.".to_string());
			},
		};

		let token = match token_for(&candidate) {
			Ok(token) => token,
			Err(e) => return bad_request(e),
		};

		json_response(&ReconfigureResponse {
			stream_changed: diff.stream_changed,
			compositor_changed: diff.compositor_changed,
			outcome,
			token: Some(token),
		})
	}

	pub(super) async fn config_confirm(
		&self,
		request: Request<hyper::body::Incoming>,
		params: HashMap<String, String>,
	) -> Response<Full<Bytes>> {
		let Some(provided_token) = params.get("token") else {
			return bad_request("Missing 'token' query parameter.".to_string());
		};

		let candidate = match read_json_body(request).await {
			Ok(candidate) => candidate,
			Err(e) => return bad_request(e),
		};

		let expected_token = match token_for(&candidate) {
			Ok(token) => token,
			Err(e) => return bad_request(e),
		};
		if &expected_token != provided_token {
			tracing::warn!("Config confirm rejected: token doesn't match the submitted candidate (stale preview?)");
			return bad_request(
				"Token does not match the submitted config -- request a fresh preview.".to_string(),
			);
		}

		if let Err(e) = self.persist_candidate(&candidate) {
			tracing::error!("Failed to persist config: {e}");
			return bad_request("Failed to persist configuration.".to_string());
		}

		// Recompute the diff at apply time rather than trusting the preview's -- the
		// currently-active config may have changed since the preview was issued.
		let (diff, outcome) = match self.backend.reconfigure(candidate.clone()).await {
			Ok(result) => result,
			Err(e) => {
				tracing::warn!("reconfigure() (confirm) failed: {e}");
				return bad_request("Config saved, but failed to classify the reconfiguration.".to_string());
			},
		};

		// Actually apply it -- effective for the next session this backend launches, never one
		// already active (see SessionManager::apply_config's docs). Best-effort: the config is
		// already safely persisted to disk at this point regardless.
		if let Err(e) = self.backend.apply_reconfigure(candidate).await {
			tracing::warn!("Config saved, but failed to apply it live: {e}");
		}

		json_response(&ReconfigureResponse {
			stream_changed: diff.stream_changed,
			compositor_changed: diff.compositor_changed,
			outcome,
			token: None,
		})
	}

	/// Merge `candidate`'s fields into the on-disk `config.toml` and write the result
	/// atomically. See `ugs_config::merge::merge_reconfigurable_toml` for what's preserved vs.
	/// overwritten.
	fn persist_candidate(&self, candidate: &ReconfigurableConfigDto) -> Result<(), String> {
		let raw = ugs_config::read_with_fallback(&self.config_path)?;
		let merged = ugs_config::merge::merge_reconfigurable_toml(&raw, candidate)?;
		ugs_config::atomic_write(&self.config_path, &merged)
	}
}
