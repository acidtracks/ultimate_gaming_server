//! Video/audio/control streaming: encoding, packetization, encryption, and the UDP transport for
//! all three GameStream media channels. Depends only on `ugs-interop` and `ugs-encoders` -- no
//! dependency on `ugs-compositor`, `ugs-session`, or `ugs-backend`.

#![allow(clippy::result_unit_err)]

use serde::Deserialize;
use serde::Serialize;

use crate::audio::AudioStreamConfig;
use crate::control::ControlStreamConfig;
use crate::video::VideoStreamConfig;

pub mod audio;
pub mod control;
mod crypto;
pub mod video;

/// Receiver side of the session's current encryption keys, refreshed on session resume.
pub type SessionKeysReceiver = tokio::sync::watch::Receiver<ugs_interop::keys::SessionKeyData>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamConfig {
	/// Port to bind the RTSP server to.
	pub port: u16,

	/// Configuration for the video stream.
	pub video: VideoStreamConfig,

	/// Configuration for the audio stream.
	pub audio: AudioStreamConfig,

	/// Configuration for the control stream.
	pub control: ControlStreamConfig,

	/// Time in seconds since last ping after which the stream closes.
	pub timeout: u64,
}

impl Default for StreamConfig {
	fn default() -> Self {
		Self {
			port: 48010,
			video: Default::default(),
			audio: Default::default(),
			control: Default::default(),
			timeout: 60,
		}
	}
}

#[derive(Debug)]
#[repr(C)]
struct RtpHeader {
	header: u8,
	packet_type: u8,
	sequence_number: u16,
	timestamp: u32,
	ssrc: u32,
}

impl RtpHeader {}
