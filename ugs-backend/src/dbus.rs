//! D-Bus service boundary (`org.ugs.Backend`) exposing `SessionManager` to
//! `ugs-frontend`.
//!
//! The wire types here (`*Dto`) exist because the in-process domain types either use
//! architecture-dependent sizes zvariant can't represent (`usize`), non-serializable handles
//! (`SessionKeys::Rx`'s `watch::Receiver`), or types (`PathBuf`) with no D-Bus signature. Every
//! enum crosses as its already-established `u32`/`u8` wire representation (see
//! `ugs_encoders::VideoFormat` etc.'s `TryFrom<u32>`, and `AudioChannels`'s `From<u8>`)
//! rather than deriving `zvariant::Type` on the domain enums, so this module is the only place
//! that needs to know about the D-Bus transport at all.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zvariant::Type;

use ugs_apps::ApplicationConfig;
use ugs_encoders::{
	VideoChromaSampling, VideoConvertBackend, VideoDynamicRange, VideoEncoderBackend, VideoFormat, VideoImportBackend,
};
use ugs_interop::reconfigure::{ConfigDiff, ReconfigureOutcome};

use ugs_compositor::{CompositorConfig, KeyboardConfig};
use ugs_session::manager::{SessionError, SessionManager};
use ugs_session::reconfigure::ReconfigurableConfig;
use ugs_stream::audio::{
	AudioChannels, AudioConfig, AudioStreamConfig, AudioStreamContext, OpusStreamConfig,
};
use ugs_stream::control::input::gamepad::{GamepadConfig, HomeButtonConfig};
use ugs_stream::control::ControlStreamConfig;
use ugs_stream::video::{VideoStreamConfig, VideoStreamContext};

/// Re-exported so `ugs-config`'s merge logic can serialize a *real* config struct (proper
/// string-tagged enums, matching what `Config::load()` actually parses back) instead of the
/// D-Bus wire DTOs above (raw `u8` enum values) -- see `ugs_config::merge`'s doc comment for
/// why that distinction matters.
pub use ugs_compositor::CompositorConfig as RealCompositorConfig;
pub use ugs_stream::audio::AudioStreamConfig as RealAudioStreamConfig;
pub use ugs_stream::control::ControlStreamConfig as RealControlStreamConfig;
pub use ugs_stream::video::VideoStreamConfig as RealVideoStreamConfig;
use ugs_session::{SessionContext, SessionKeyData, SessionKeys};

pub const SERVICE_NAME: &str = "org.ugs.Backend";
pub const OBJECT_PATH: &str = "/org/ugs/Backend";

/// `boxart`/`stdout`/`stderr` use `""` for "unset" instead of `zvariant::Optional` — D-Bus has
/// no native nullability and none of these three are ever meaningfully the empty string.
#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct ApplicationConfigDto {
	pub title: String,
	pub boxart: String,
	pub command: Vec<String>,
	pub pre_command: Vec<Vec<String>>,
	pub post_command: Vec<Vec<String>>,
	pub stdout: String,
	pub stderr: String,
	pub launch_timeout_secs: u64,
}

impl From<&ApplicationConfig> for ApplicationConfigDto {
	fn from(config: &ApplicationConfig) -> Self {
		Self {
			title: config.title.clone(),
			boxart: config
				.boxart
				.as_ref()
				.map(|p| p.to_string_lossy().into_owned())
				.unwrap_or_default(),
			command: config.command.clone(),
			pre_command: config.pre_command.clone(),
			post_command: config.post_command.clone(),
			stdout: config.stdout.clone().unwrap_or_default(),
			stderr: config.stderr.clone().unwrap_or_default(),
			launch_timeout_secs: config.launch_timeout_secs,
		}
	}
}

impl From<ApplicationConfigDto> for ApplicationConfig {
	fn from(dto: ApplicationConfigDto) -> Self {
		Self {
			title: dto.title,
			boxart: (!dto.boxart.is_empty()).then(|| PathBuf::from(dto.boxart)),
			command: dto.command,
			pre_command: dto.pre_command,
			post_command: dto.post_command,
			stdout: (!dto.stdout.is_empty()).then_some(dto.stdout),
			stderr: (!dto.stderr.is_empty()).then_some(dto.stderr),
			launch_timeout_secs: dto.launch_timeout_secs,
		}
	}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct SessionKeyDataDto {
	pub remote_input_key: Vec<u8>,
	pub remote_input_key_id: i64,
}

impl From<&SessionKeyData> for SessionKeyDataDto {
	fn from(keys: &SessionKeyData) -> Self {
		Self {
			remote_input_key: keys.remote_input_key.clone(),
			remote_input_key_id: keys.remote_input_key_id,
		}
	}
}

impl From<SessionKeyDataDto> for SessionKeyData {
	fn from(dto: SessionKeyDataDto) -> Self {
		Self {
			remote_input_key: dto.remote_input_key,
			remote_input_key_id: dto.remote_input_key_id,
		}
	}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct SessionContextDto {
	pub application: ApplicationConfigDto,
	pub application_id: i32,
	pub resolution: (u32, u32),
	pub refresh_rate: u32,
	pub keys: SessionKeyDataDto,
	/// Wire representation of `AudioChannels` — see module docs.
	pub audio_channels: u8,
	pub audio_channel_mask: u32,
	pub hdr: bool,
}

impl From<SessionContextDto> for SessionContext {
	fn from(dto: SessionContextDto) -> Self {
		Self {
			application: dto.application.into(),
			application_id: dto.application_id,
			resolution: dto.resolution,
			refresh_rate: dto.refresh_rate,
			keys: SessionKeys::new(dto.keys.remote_input_key, dto.keys.remote_input_key_id),
			audio_channels: AudioChannels::from(dto.audio_channels),
			audio_channel_mask: dto.audio_channel_mask,
			hdr: dto.hdr,
		}
	}
}

/// Convert a live `SessionContext` into its wire form.
///
/// `keys` is only ever a `SessionKeys::Rx` receiver by the time a context is readable back out
/// of `SessionManager` (it's replaced with a watch channel in `initialize_session`); the current
/// key value is read synchronously off the channel via `borrow()`.
fn session_context_to_dto(context: &SessionContext) -> SessionContextDto {
	let keys = match &context.keys {
		SessionKeys::Keys(data) => SessionKeyDataDto::from(data),
		SessionKeys::Rx(rx) => SessionKeyDataDto::from(&*rx.borrow()),
	};
	SessionContextDto {
		application: ApplicationConfigDto::from(&context.application),
		application_id: context.application_id,
		resolution: context.resolution,
		refresh_rate: context.refresh_rate,
		keys,
		audio_channels: context.audio_channels as u8,
		audio_channel_mask: context.audio_channel_mask,
		hdr: context.hdr,
	}
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct VideoStreamContextDto {
	pub width: u32,
	pub height: u32,
	pub fps: u32,
	pub packet_size: u32,
	pub bitrate: u32,
	pub minimum_fec_packets: u32,
	pub qos: bool,
	/// Wire representation of `VideoFormat` — see module docs.
	pub video_format: u32,
	/// Wire representation of `VideoDynamicRange` — see module docs.
	pub dynamic_range: u32,
	/// Wire representation of `VideoChromaSampling` — see module docs.
	pub chroma_sampling_type: u32,
	pub max_reference_frames: u32,
	pub encrypt_video: bool,
}

impl From<VideoStreamContextDto> for VideoStreamContext {
	fn from(dto: VideoStreamContextDto) -> Self {
		Self {
			width: dto.width,
			height: dto.height,
			fps: dto.fps,
			packet_size: dto.packet_size as usize,
			bitrate: dto.bitrate as usize,
			minimum_fec_packets: dto.minimum_fec_packets,
			qos: dto.qos,
			video_format: VideoFormat::try_from(dto.video_format).unwrap_or_default(),
			dynamic_range: VideoDynamicRange::try_from(dto.dynamic_range).unwrap_or_default(),
			chroma_sampling_type: VideoChromaSampling::try_from(dto.chroma_sampling_type).unwrap_or_default(),
			max_reference_frames: dto.max_reference_frames,
			encrypt_video: dto.encrypt_video,
		}
	}
}

impl From<&VideoStreamContext> for VideoStreamContextDto {
	fn from(context: &VideoStreamContext) -> Self {
		Self {
			width: context.width,
			height: context.height,
			fps: context.fps,
			packet_size: context.packet_size as u32,
			bitrate: context.bitrate as u32,
			minimum_fec_packets: context.minimum_fec_packets,
			qos: context.qos,
			video_format: context.video_format as u32,
			dynamic_range: context.dynamic_range as u32,
			chroma_sampling_type: context.chroma_sampling_type as u32,
			max_reference_frames: context.max_reference_frames,
			encrypt_video: context.encrypt_video,
		}
	}
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct OpusStreamConfigDto {
	/// Wire representation of `AudioChannels` — see module docs.
	pub channels: u8,
	pub streams: u8,
	pub coupled_streams: u8,
	pub mapping: [u8; 8],
	pub bitrate: u32,
}

impl From<OpusStreamConfigDto> for OpusStreamConfig {
	fn from(dto: OpusStreamConfigDto) -> Self {
		Self {
			channels: AudioChannels::from(dto.channels),
			streams: dto.streams,
			coupled_streams: dto.coupled_streams,
			mapping: dto.mapping,
			bitrate: dto.bitrate,
		}
	}
}

impl From<&OpusStreamConfig> for OpusStreamConfigDto {
	fn from(config: &OpusStreamConfig) -> Self {
		Self {
			channels: config.channels as u8,
			streams: config.streams,
			coupled_streams: config.coupled_streams,
			mapping: config.mapping,
			bitrate: config.bitrate,
		}
	}
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct AudioConfigDto {
	/// Wire representation of `AudioChannels` — see module docs.
	pub channels: u8,
	pub channel_mask: u32,
	pub high_quality: bool,
	pub stream_config: OpusStreamConfigDto,
}

impl From<AudioConfigDto> for AudioConfig {
	fn from(dto: AudioConfigDto) -> Self {
		Self {
			channels: AudioChannels::from(dto.channels),
			channel_mask: dto.channel_mask,
			high_quality: dto.high_quality,
			stream_config: dto.stream_config.into(),
		}
	}
}

impl From<&AudioConfig> for AudioConfigDto {
	fn from(config: &AudioConfig) -> Self {
		Self {
			channels: config.channels as u8,
			channel_mask: config.channel_mask,
			high_quality: config.high_quality,
			stream_config: (&config.stream_config).into(),
		}
	}
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct AudioStreamContextDto {
	pub packet_duration_ms: u32,
	pub qos: bool,
	pub audio_config: AudioConfigDto,
	pub encrypt_audio: bool,
}

impl From<AudioStreamContextDto> for AudioStreamContext {
	fn from(dto: AudioStreamContextDto) -> Self {
		Self {
			packet_duration_ms: dto.packet_duration_ms,
			qos: dto.qos,
			audio_config: dto.audio_config.into(),
			encrypt_audio: dto.encrypt_audio,
		}
	}
}

impl From<&AudioStreamContext> for AudioStreamContextDto {
	fn from(context: &AudioStreamContext) -> Self {
		Self {
			packet_duration_ms: context.packet_duration_ms,
			qos: context.qos,
			audio_config: (&context.audio_config).into(),
			encrypt_audio: context.encrypt_audio,
		}
	}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct KeyboardConfigDto {
	pub layout: String,
	pub variant: String,
	pub model: String,
	/// `""` for "unset" (see `ApplicationConfigDto`'s doc for why).
	pub options: String,
}

impl From<&KeyboardConfig> for KeyboardConfigDto {
	fn from(config: &KeyboardConfig) -> Self {
		Self {
			layout: config.layout.clone(),
			variant: config.variant.clone(),
			model: config.model.clone(),
			options: config.options.clone().unwrap_or_default(),
		}
	}
}

impl From<KeyboardConfigDto> for KeyboardConfig {
	fn from(dto: KeyboardConfigDto) -> Self {
		Self {
			layout: dto.layout,
			variant: dto.variant,
			model: dto.model,
			options: (!dto.options.is_empty()).then_some(dto.options),
		}
	}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct CompositorConfigDto {
	/// `""` for "unset" (see `ApplicationConfigDto`'s doc for why).
	pub gpu: String,
	pub hdr: bool,
	pub keyboard: KeyboardConfigDto,
}

impl From<&CompositorConfig> for CompositorConfigDto {
	fn from(config: &CompositorConfig) -> Self {
		Self {
			gpu: config.gpu.clone().unwrap_or_default(),
			hdr: config.hdr,
			keyboard: (&config.keyboard).into(),
		}
	}
}

impl From<CompositorConfigDto> for CompositorConfig {
	fn from(dto: CompositorConfigDto) -> Self {
		Self {
			gpu: (!dto.gpu.is_empty()).then_some(dto.gpu),
			hdr: dto.hdr,
			keyboard: dto.keyboard.into(),
		}
	}
}

/// Enums cross as their established `u8` wire representation (see the module docs) -- 0 =
/// `Auto`, 1 = `Vulkan`, 2 = `Nvenc`/`Bt2020Pq` as applicable per field, matching each domain
/// enum's own variant order.
#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct VideoStreamConfigDto {
	pub port: u16,
	pub fec_percentage: u8,
	pub encrypt: bool,
	pub log_frame_spikes: bool,
	pub import: u8,
	pub convert: u8,
	pub encoder: u8,
}

impl From<&VideoStreamConfig> for VideoStreamConfigDto {
	fn from(config: &VideoStreamConfig) -> Self {
		Self {
			port: config.port,
			fec_percentage: config.fec_percentage,
			encrypt: config.encrypt,
			log_frame_spikes: config.log_frame_spikes,
			import: config.import as u8,
			convert: config.convert as u8,
			encoder: config.encoder as u8,
		}
	}
}

impl TryFrom<VideoStreamConfigDto> for VideoStreamConfig {
	type Error = SessionError;

	fn try_from(dto: VideoStreamConfigDto) -> Result<Self, Self::Error> {
		Ok(Self {
			port: dto.port,
			fec_percentage: dto.fec_percentage,
			encrypt: dto.encrypt,
			log_frame_spikes: dto.log_frame_spikes,
			import: match dto.import {
				0 => VideoImportBackend::Auto,
				1 => VideoImportBackend::Vulkan,
				_ => return Err(SessionError::Internal),
			},
			convert: match dto.convert {
				0 => VideoConvertBackend::Auto,
				1 => VideoConvertBackend::Vulkan,
				_ => return Err(SessionError::Internal),
			},
			encoder: match dto.encoder {
				0 => VideoEncoderBackend::Auto,
				1 => VideoEncoderBackend::Vulkan,
				2 => VideoEncoderBackend::Nvenc,
				_ => return Err(SessionError::Internal),
			},
		})
	}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct AudioStreamConfigDto {
	pub port: u16,
}

impl From<&AudioStreamConfig> for AudioStreamConfigDto {
	fn from(config: &AudioStreamConfig) -> Self {
		Self { port: config.port }
	}
}

impl From<AudioStreamConfigDto> for AudioStreamConfig {
	fn from(dto: AudioStreamConfigDto) -> Self {
		Self { port: dto.port }
	}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct HomeButtonConfigDto {
	pub hold_ms: u64,
	pub rumble_duration_ms: u64,
	pub rumble_intensity: f64,
	pub suppress_home: bool,
}

impl From<&HomeButtonConfig> for HomeButtonConfigDto {
	fn from(config: &HomeButtonConfig) -> Self {
		Self {
			hold_ms: config.hold_ms,
			rumble_duration_ms: config.rumble_duration_ms,
			rumble_intensity: config.rumble_intensity,
			suppress_home: config.suppress_home,
		}
	}
}

impl From<HomeButtonConfigDto> for HomeButtonConfig {
	fn from(dto: HomeButtonConfigDto) -> Self {
		Self {
			hold_ms: dto.hold_ms,
			rumble_duration_ms: dto.rumble_duration_ms,
			rumble_intensity: dto.rumble_intensity,
			suppress_home: dto.suppress_home,
		}
	}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct GamepadConfigDto {
	pub home_button: HomeButtonConfigDto,
}

impl From<&GamepadConfig> for GamepadConfigDto {
	fn from(config: &GamepadConfig) -> Self {
		Self {
			home_button: (&config.home_button).into(),
		}
	}
}

impl From<GamepadConfigDto> for GamepadConfig {
	fn from(dto: GamepadConfigDto) -> Self {
		Self {
			home_button: dto.home_button.into(),
		}
	}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct ControlStreamConfigDto {
	pub port: u16,
	pub gamepad: GamepadConfigDto,
}

impl From<&ControlStreamConfig> for ControlStreamConfigDto {
	fn from(config: &ControlStreamConfig) -> Self {
		Self {
			port: config.port,
			gamepad: (&config.gamepad).into(),
		}
	}
}

impl From<ControlStreamConfigDto> for ControlStreamConfig {
	fn from(dto: ControlStreamConfigDto) -> Self {
		Self {
			port: dto.port,
			gamepad: dto.gamepad.into(),
		}
	}
}

/// A candidate config to diff against the currently-active one -- see
/// `ugs_session::reconfigure::ReconfigurableConfig`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
pub struct ReconfigurableConfigDto {
	pub address: String,
	pub stream_timeout: u64,
	pub compositor: CompositorConfigDto,
	pub video: VideoStreamConfigDto,
	pub audio: AudioStreamConfigDto,
	pub control: ControlStreamConfigDto,
}

impl TryFrom<ReconfigurableConfigDto> for ReconfigurableConfig {
	type Error = SessionError;

	fn try_from(dto: ReconfigurableConfigDto) -> Result<Self, Self::Error> {
		Ok(Self {
			address: dto.address,
			stream_timeout: dto.stream_timeout,
			compositor: dto.compositor.into(),
			video: dto.video.try_into()?,
			audio: dto.audio.into(),
			control: dto.control.into(),
		})
	}
}

/// `ugs_interop::reconfigure::ConfigDiff` crosses as this Dto rather than deriving `Type`
/// directly on the domain struct, per the module docs (dbus.rs is the only place that knows
/// about the D-Bus transport).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, Type)]
pub struct ConfigDiffDto {
	pub stream_changed: bool,
	pub compositor_changed: bool,
}

impl From<ConfigDiff> for ConfigDiffDto {
	fn from(diff: ConfigDiff) -> Self {
		Self {
			stream_changed: diff.stream_changed,
			compositor_changed: diff.compositor_changed,
		}
	}
}

/// `ugs_interop::reconfigure::ReconfigureOutcome` crosses as its `u8` wire representation: 0 =
/// `AppliedHot`, 1 = `EncoderRebuilt`, 2 = `SessionRestartRequired`.
fn reconfigure_outcome_to_u8(outcome: ReconfigureOutcome) -> u8 {
	match outcome {
		ReconfigureOutcome::AppliedHot => 0,
		ReconfigureOutcome::EncoderRebuilt => 1,
		ReconfigureOutcome::SessionRestartRequired => 2,
	}
}

/// D-Bus-facing wrapper around `SessionManager`, exposed as `org.ugs.Backend`.
pub struct BackendService {
	session_manager: SessionManager,
	compositor_config: CompositorConfig,
}

impl BackendService {
	pub fn new(session_manager: SessionManager, compositor_config: CompositorConfig) -> Self {
		Self {
			session_manager,
			compositor_config,
		}
	}
}

#[zbus::interface(name = "org.ugs.Backend")]
impl BackendService {
	/// Whether the backend's GPU supports HDR-capable render formats.
	async fn get_capabilities(&self) -> bool {
		self.compositor_config.hdr && ugs_compositor::probe_hdr_support(&self.compositor_config)
	}

	async fn initialize_session(&self, context: SessionContextDto) -> Result<(), SessionError> {
		self.session_manager.initialize_session(context.into()).await
	}

	async fn launch_session(&self) -> Result<(), SessionError> {
		self.session_manager.launch_session().await
	}

	async fn set_stream_context(
		&self,
		video: VideoStreamContextDto,
		audio: AudioStreamContextDto,
	) -> Result<(), SessionError> {
		self.session_manager
			.set_stream_context(video.into(), audio.into())
			.await
	}

	async fn start_session(&self) -> Result<(), SessionError> {
		self.session_manager.start_session().await
	}

	async fn stop_session(&self) -> Result<(), SessionError> {
		self.session_manager.stop_session().await
	}

	async fn update_keys(&self, keys: SessionKeyDataDto) -> Result<(), SessionError> {
		self.session_manager.update_keys(keys.into()).await
	}

	/// Returns `(true, context)` if a session exists, or `(false, _)` otherwise.
	///
	/// A plain `Option<SessionContextDto>` can't cross D-Bus directly (no native nullability —
	/// see the module docs), so presence is signalled by the leading `bool` instead.
	async fn get_session_context(&self) -> (bool, SessionContextDto) {
		match self.session_manager.get_session_context().await {
			Some(context) => (true, session_context_to_dto(&context)),
			None => (false, SessionContextDto::default()),
		}
	}

	/// Classify which action tier applying `candidate` would require, without applying
	/// anything. Returns `(diff, outcome)`: `diff` breaks the classification down by
	/// section (useful for a caller to explain the change to a user, e.g. in a preview
	/// UI), `outcome` is the single most-severe tier `diff` resolves to.
	async fn reconfigure(&self, candidate: ReconfigurableConfigDto) -> Result<(ConfigDiffDto, u8), SessionError> {
		let candidate: ReconfigurableConfig = candidate.try_into()?;
		let diff = self.session_manager.diff_config(&candidate).await;
		Ok((diff.into(), reconfigure_outcome_to_u8(diff.outcome())))
	}

	/// Actually apply `candidate`, effective for the *next* session this backend launches --
	/// never anything already active (see `SessionManager::apply_config`'s docs for why that's
	/// safe unconditionally). Deliberately separate from `reconfigure()`: that one is called at
	/// *preview* time too (before anything is persisted), and must stay a pure classification.
	async fn apply_reconfigure(&self, candidate: ReconfigurableConfigDto) -> Result<(), SessionError> {
		let candidate: ReconfigurableConfig = candidate.try_into()?;
		self.session_manager.apply_config(candidate).await;
		Ok(())
	}
}
