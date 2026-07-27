//! `POST /config/preview` and `POST /config/confirm` -- the reconfiguration HTTP flow.
//!
//! Both accept a JSON body deserializing into `ugs_backend::dbus::ReconfigurableConfigDto` (the
//! same wire type the D-Bus `reconfigure()` RPC uses -- see that method's docs). `preview`
//! classifies the change against the backend's currently-active config without persisting
//! anything, returning a `token` (a SHA-256 fingerprint of the exact candidate submitted).
//! `confirm` requires that same token back: the server recomputes it from the confirm request's
//! own body and rejects a mismatch, so a client can't confirm a config it never previewed
//! (e.g. a stale form submission) without this needing any server-side session state. On a
//! match, it persists the candidate into `config.toml` atomically (see `crate::config_file`)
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

use super::Webserver;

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
		Err(e) => return super::bad_request(format!("Failed to serialize response: {e}")),
	};
	Response::builder()
		.status(StatusCode::OK)
		.header("content-type", "application/json")
		.body(Full::new(Bytes::from(bytes)))
		.unwrap_or_else(|_| super::bad_request("Failed to build response.".to_string()))
}

impl Webserver {
	pub(super) async fn config_preview(&self, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
		let candidate = match read_json_body(request).await {
			Ok(candidate) => candidate,
			Err(e) => return super::bad_request(e),
		};

		let (diff, outcome) = match self.backend.reconfigure(candidate.clone()).await {
			Ok(result) => result,
			Err(e) => {
				tracing::warn!("reconfigure() (preview) failed: {e}");
				return super::bad_request("Failed to compute config diff.".to_string());
			},
		};

		let token = match token_for(&candidate) {
			Ok(token) => token,
			Err(e) => return super::bad_request(e),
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
			return super::bad_request("Missing 'token' query parameter.".to_string());
		};

		let candidate = match read_json_body(request).await {
			Ok(candidate) => candidate,
			Err(e) => return super::bad_request(e),
		};

		let expected_token = match token_for(&candidate) {
			Ok(token) => token,
			Err(e) => return super::bad_request(e),
		};
		if &expected_token != provided_token {
			tracing::warn!("Config confirm rejected: token doesn't match the submitted candidate (stale preview?)");
			return super::bad_request(
				"Token does not match the submitted config -- request a fresh preview.".to_string(),
			);
		}

		if let Err(e) = self.persist_candidate(&candidate) {
			tracing::error!("Failed to persist config: {e}");
			return super::bad_request("Failed to persist configuration.".to_string());
		}

		// Recompute the diff at apply time rather than trusting the preview's -- the
		// currently-active config may have changed since the preview was issued.
		let (diff, outcome) = match self.backend.reconfigure(candidate).await {
			Ok(result) => result,
			Err(e) => {
				tracing::warn!("reconfigure() (confirm) failed: {e}");
				return super::bad_request("Config saved, but failed to classify the reconfiguration.".to_string());
			},
		};

		json_response(&ReconfigureResponse {
			stream_changed: diff.stream_changed,
			compositor_changed: diff.compositor_changed,
			outcome,
			token: None,
		})
	}

	/// Merge `candidate`'s fields into the on-disk `config.toml` and write the result
	/// atomically. See `merge_reconfigurable_toml` for what's preserved vs. overwritten.
	fn persist_candidate(&self, candidate: &ReconfigurableConfigDto) -> Result<(), String> {
		let raw = crate::config_file::read_with_fallback(&self.config_path)?;
		let merged = merge_reconfigurable_toml(&raw, candidate)?;
		crate::config_file::atomic_write(&self.config_path, &merged)
	}
}

/// Merge `candidate`'s fields into `raw` (an existing `config.toml`'s contents), preserving
/// every other key (`name`, `webserver`, `application`, `application_scanner`, `stream.port`)
/// untouched, and return the result re-serialized. Pulled out of `persist_candidate` as a pure
/// function so it's unit-testable without a live `Webserver`/D-Bus connection.
fn merge_reconfigurable_toml(raw: &str, candidate: &ReconfigurableConfigDto) -> Result<String, String> {
	let mut document: toml::Table = toml::from_str(raw).map_err(|e| format!("Failed to parse config.toml: {e}"))?;

	document.insert("address".to_string(), toml::Value::String(candidate.address.clone()));

	let mut stream = document
		.get("stream")
		.and_then(|v| v.as_table())
		.cloned()
		.unwrap_or_default();
	stream.insert(
		"timeout".to_string(),
		toml::Value::Integer(candidate.stream_timeout as i64),
	);
	stream.insert(
		"video".to_string(),
		toml::Value::try_from(&candidate.video).map_err(|e| format!("Failed to serialize video config: {e}"))?,
	);
	stream.insert(
		"audio".to_string(),
		toml::Value::try_from(&candidate.audio).map_err(|e| format!("Failed to serialize audio config: {e}"))?,
	);
	stream.insert(
		"control".to_string(),
		toml::Value::try_from(&candidate.control).map_err(|e| format!("Failed to serialize control config: {e}"))?,
	);
	document.insert("stream".to_string(), toml::Value::Table(stream));

	document.insert(
		"compositor".to_string(),
		toml::Value::try_from(&candidate.compositor)
			.map_err(|e| format!("Failed to serialize compositor config: {e}"))?,
	);

	toml::to_string_pretty(&document).map_err(|e| format!("Failed to serialize config.toml: {e}"))
}

#[cfg(test)]
mod tests {
	use super::*;
	use ugs_backend::dbus::{CompositorConfigDto, ControlStreamConfigDto, KeyboardConfigDto, VideoStreamConfigDto};

	const SAMPLE_CONFIG: &str = r#"
name = "Ultimate Gaming Server"
address = "0.0.0.0"

[webserver]
port = 47989
port_https = 47984
enable_pairing = true
certificate = "$HOME/.config/ultimate-gaming-server/cert.pem"
private_key = "$HOME/.config/ultimate-gaming-server/key.pem"

[stream]
port = 48010
timeout = 60

[stream.video]
port = 47998
fec_percentage = 20
encrypt = false
log_frame_spikes = false
encoder = "auto"

[stream.audio]
port = 48000

[stream.control]
port = 47999

[[application]]
title = "Steam"
command = ["/path/to/steam-launch.sh", "steam://open/bigpicture"]
launch_timeout_secs = 2

[compositor]
hdr = true

[compositor.keyboard]
layout = "us"
variant = ""
model = ""
"#;

	fn candidate_matching_sample() -> ReconfigurableConfigDto {
		ReconfigurableConfigDto {
			address: "0.0.0.0".to_string(),
			stream_timeout: 60,
			compositor: CompositorConfigDto {
				gpu: String::new(),
				hdr: true,
				keyboard: KeyboardConfigDto {
					layout: "us".to_string(),
					variant: String::new(),
					model: String::new(),
					options: String::new(),
				},
			},
			video: VideoStreamConfigDto {
				port: 47998,
				fec_percentage: 20,
				encrypt: false,
				log_frame_spikes: false,
				import: 0,
				convert: 0,
				encoder: 0,
			},
			audio: Default::default(),
			control: ControlStreamConfigDto {
				port: 47999,
				gamepad: Default::default(),
			},
		}
	}

	#[test]
	fn merge_preserves_untouched_sections() {
		let merged = merge_reconfigurable_toml(SAMPLE_CONFIG, &candidate_matching_sample()).unwrap();
		let document: toml::Table = toml::from_str(&merged).unwrap();

		// Sections this endpoint never touches must survive byte-for-byte in structure.
		assert_eq!(document["name"].as_str(), Some("Ultimate Gaming Server"));
		assert_eq!(document["webserver"]["port"].as_integer(), Some(47989));
		assert_eq!(
			document["webserver"]["certificate"].as_str(),
			Some("$HOME/.config/ultimate-gaming-server/cert.pem")
		);
		let applications = document["application"].as_array().unwrap();
		assert_eq!(applications.len(), 1);
		assert_eq!(applications[0]["title"].as_str(), Some("Steam"));
		// stream.port isn't part of ReconfigurableConfigDto -- must survive untouched too.
		assert_eq!(document["stream"]["port"].as_integer(), Some(48010));
	}

	#[test]
	fn merge_applies_changed_fields() {
		let mut candidate = candidate_matching_sample();
		candidate.compositor.hdr = false;
		candidate.video.encoder = 2; // Nvenc

		let merged = merge_reconfigurable_toml(SAMPLE_CONFIG, &candidate).unwrap();
		let document: toml::Table = toml::from_str(&merged).unwrap();

		assert_eq!(document["compositor"]["hdr"].as_bool(), Some(false));
		assert_eq!(document["stream"]["video"]["encoder"].as_integer(), Some(2));
	}

	#[test]
	fn merge_output_reparses_and_round_trips_unchanged_fields() {
		// Merging with a candidate that matches SAMPLE_CONFIG exactly should be a no-op for
		// every field it touches, even after a serialize/reparse round trip.
		let merged = merge_reconfigurable_toml(SAMPLE_CONFIG, &candidate_matching_sample()).unwrap();
		let reparsed = merge_reconfigurable_toml(&merged, &candidate_matching_sample()).unwrap();
		assert_eq!(merged, reparsed);
	}
}
