//! Video encoding and streaming pipeline.
//!
//! This module handles video encoding, with a swappable import/convert/encode backend per
//! stage (see the `import`, `convert`, and `encode` submodules), and packetization for
//! network transmission.

use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use async_shutdown::ShutdownManager;
use tokio::sync::{broadcast, mpsc, watch, Notify};

use crate::SessionKeysReceiver;
use ugs_interop::frame::{ExportedFrame, FrameColorSpace, HdrMetadata, HdrModeState};
use ugs_interop::shutdown::SessionShutdownReason;

use crate::video::packetizer::Packetizer;
use crate::video::shard_batch::ShardBatch;
use crate::video::{FrameStats, VideoStreamConfig, VideoStreamContext};

use ugs_encoders::convert::{AnyFrameConverter, ConvertError};
use ugs_encoders::encode::{
	AnyVideoEncoder, ColorDesc, EncodeError, EncodedPacket, EncoderInput, EncoderInputKind, NvencEncoderAdapter,
	VulkanEncoder,
};
use ugs_encoders::import::AnyFrameImporter;
use ugs_encoders::{
	ResolvedVideoConvertBackend, ResolvedVideoEncoderBackend, ResolvedVideoImportBackend, VideoChromaSampling,
	VideoDynamicRange, VideoFormat,
};

use pixelforge::{
	Codec, ColorConverterConfig, ColorSpace, EncodeConfig, OutputFormat, PixelFormat, RateControlMode, VideoContext,
	VideoContextBuilder,
};

/// scRGB reference white: linear value 1.0 maps to 80 cd/m² (IEC 61966-2-2).
const SCRGB_REFERENCE_WHITE_NITS: f32 = 80.0;
/// SDR reference white for HDR transport, per ITU-R BT.2408 (203 cd/m²).
const BT2408_SDR_REFERENCE_NITS: f32 = 203.0;

pub(crate) struct VideoPipeline {}

/// A single frame's latency breakdown for periodic summary reporting.
struct LatencySample {
	channel_wait: std::time::Duration,
	import: std::time::Duration,
	convert: std::time::Duration,
	encode: std::time::Duration,
	packetize: std::time::Duration,
	send: std::time::Duration,
	total: std::time::Duration,
	encoded_bytes: usize,
	is_key_frame: bool,
}

/// Log a summary of latency statistics over a batch of samples.
///
/// `elapsed` is the wall-clock time the batch was collected over, used to
/// derive throughput (fps, bitrate).
fn log_latency_summary(samples: &[LatencySample], elapsed: std::time::Duration) {
	let n = samples.len();
	if n == 0 {
		return;
	}

	let elapsed_s = elapsed.as_secs_f64().max(f64::EPSILON);
	let bytes_total: usize = samples.iter().map(|s| s.encoded_bytes).sum();
	let keyframes = samples.iter().filter(|s| s.is_key_frame).count();

	let mut totals: Vec<u64> = samples.iter().map(|s| s.total.as_micros() as u64).collect();
	totals.sort_unstable();

	let mut channel: Vec<u64> = samples.iter().map(|s| s.channel_wait.as_micros() as u64).collect();
	channel.sort_unstable();

	let mut imports: Vec<u64> = samples.iter().map(|s| s.import.as_micros() as u64).collect();
	imports.sort_unstable();

	let mut converts: Vec<u64> = samples.iter().map(|s| s.convert.as_micros() as u64).collect();
	converts.sort_unstable();

	let mut encodes: Vec<u64> = samples.iter().map(|s| s.encode.as_micros() as u64).collect();
	encodes.sort_unstable();

	let mut packetizes: Vec<u64> = samples.iter().map(|s| s.packetize.as_micros() as u64).collect();
	packetizes.sort_unstable();

	let mut sends: Vec<u64> = samples.iter().map(|s| s.send.as_micros() as u64).collect();
	sends.sort_unstable();

	let p50 = |v: &[u64]| v[v.len() / 2];
	let p95 = |v: &[u64]| v[(v.len() as f64 * 0.95) as usize];
	let p99 = |v: &[u64]| v[(v.len() as f64 * 0.99) as usize];

	tracing::debug!(
		frames = n,
		fps = (n as f64 / elapsed_s).round() as u32,
		bitrate_kbps = ((bytes_total * 8) as f64 / elapsed_s / 1000.0).round() as u64,
		keyframes,
		total_p50_us = p50(&totals),
		total_p95_us = p95(&totals),
		total_p99_us = p99(&totals),
		channel_p50_us = p50(&channel),
		channel_p95_us = p95(&channel),
		channel_p99_us = p99(&channel),
		import_p50_us = p50(&imports),
		convert_p50_us = p50(&converts),
		convert_p95_us = p95(&converts),
		convert_p99_us = p99(&converts),
		encode_p50_us = p50(&encodes),
		encode_p95_us = p95(&encodes),
		encode_p99_us = p99(&encodes),
		packetize_p50_us = p50(&packetizes),
		send_p50_us = p50(&sends),
		send_p95_us = p95(&sends),
		send_p99_us = p99(&sends),
		"Frame latency summary (μs)"
	);
}

impl VideoPipeline {
	#[allow(clippy::too_many_arguments)]
	pub fn new(
		frame_rx: std::sync::mpsc::Receiver<ExportedFrame>,
		config: VideoStreamConfig,
		context: VideoStreamContext,
		keys_rx: SessionKeysReceiver,
		packet_tx: mpsc::Sender<ShardBatch>,
		idr_frame_request_rx: broadcast::Receiver<()>,
		reset_request_rx: broadcast::Receiver<()>,
		stop_session_manager: ShutdownManager<SessionShutdownReason>,
		hdr_metadata_tx: watch::Sender<HdrModeState>,
		start_notify: Arc<Notify>,
		stats_tx: tokio::sync::broadcast::Sender<FrameStats>,
	) -> Result<Self, ()> {
		tracing::debug!("Initializing video pipeline.");

		let inner = VideoPipelineInner {
			config,
			context,
			keys_rx,
		};

		std::thread::Builder::new()
			.name("video-pipeline".to_string())
			.spawn(move || {
				inner.run(
					frame_rx,
					packet_tx,
					idr_frame_request_rx,
					reset_request_rx,
					stop_session_manager,
					hdr_metadata_tx,
					start_notify,
					stats_tx,
				);
			})
			.map_err(|e| tracing::error!("Failed to start video pipeline thread: {e}"))?;

		Ok(Self {})
	}
}

struct VideoPipelineInner {
	config: VideoStreamConfig,
	context: VideoStreamContext,
	keys_rx: SessionKeysReceiver,
}

impl VideoPipelineInner {
	#[allow(clippy::too_many_arguments)]
	fn run(
		self,
		frame_rx: std::sync::mpsc::Receiver<ExportedFrame>,
		packet_tx: mpsc::Sender<ShardBatch>,
		idr_frame_request_rx: broadcast::Receiver<()>,
		reset_request_rx: broadcast::Receiver<()>,
		stop_session_manager: ShutdownManager<SessionShutdownReason>,
		hdr_metadata_tx: watch::Sender<HdrModeState>,
		start_notify: Arc<Notify>,
		stats_tx: tokio::sync::broadcast::Sender<FrameStats>,
	) {
		tracing::debug!("Starting video pipeline.");

		// Trigger session shutdown if we exit unexpectedly.
		let _session_stop_token =
			stop_session_manager.trigger_shutdown_token(SessionShutdownReason::VideoEncoderStopped);
		let _delay_stop = stop_session_manager.delay_shutdown_token();

		// Wait for the start signal before entering the encode loop.
		let rt = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.expect("Failed to build tokio runtime for video pipeline");
		rt.block_on(start_notify.notified());

		// Create the encoder.
		let (context, convert_backend, importer, encoder) = match self.create_encoder() {
			Ok(result) => result,
			Err(e) => {
				tracing::error!("Failed to create video encoder: {e}");
				return;
			},
		};

		// Start the capture and encoding loop.
		if let Err(e) = self.run_encoding_loop(
			frame_rx,
			context,
			convert_backend,
			importer,
			encoder,
			packet_tx,
			idr_frame_request_rx,
			reset_request_rx,
			stop_session_manager,
			hdr_metadata_tx,
			stats_tx,
		) {
			tracing::error!("Video encoding loop failed: {e}");
		}

		tracing::debug!("Video pipeline stopped.");
	}

	#[allow(clippy::type_complexity)]
	fn create_encoder(
		&self,
	) -> Result<
		(
			VideoContext,
			ResolvedVideoConvertBackend,
			AnyFrameImporter,
			AnyVideoEncoder,
		),
		String,
	> {
		let ctx = &self.context;

		let import_backend = ResolvedVideoImportBackend::resolve(self.config.import)?;
		let convert_backend = ResolvedVideoConvertBackend::resolve(self.config.convert)?;
		let encoder_backend = ResolvedVideoEncoderBackend::resolve(self.config.encoder)?;

		tracing::info!(
			"Video pipeline backends resolved: import={import_backend:?}, convert={convert_backend:?}, encoder={encoder_backend:?}"
		);

		// Convert our video format to pixelforge's codec.
		let codec = match ctx.video_format {
			VideoFormat::H264 => Codec::H264,
			VideoFormat::Hevc => Codec::H265,
			VideoFormat::Av1 => Codec::AV1,
		};

		// Only request the Vulkan Video Encode queue/extension when it's actually needed —
		// the NVENC backend never touches that subsystem (see `is_device_lost` docs on why
		// that subsystem is best avoided when possible).
		let mut context_builder = VideoContextBuilder::new();
		if encoder_backend == ResolvedVideoEncoderBackend::Vulkan {
			context_builder = context_builder.require_encode(codec);
		}
		let context = context_builder
			.build()
			.map_err(|e| format!("Failed to create video context: {e}"))?;

		let importer = AnyFrameImporter::new(import_backend, context.clone())?;

		// Convert bit depth / color description based on dynamic range — shared by both
		// encoder backends.
		let bit_depth = match ctx.dynamic_range {
			VideoDynamicRange::Sdr => pixelforge::EncodeBitDepth::Eight,
			VideoDynamicRange::Hdr => pixelforge::EncodeBitDepth::Ten,
		};
		let color_desc = match ctx.dynamic_range {
			VideoDynamicRange::Sdr => ColorDesc::Bt709,
			VideoDynamicRange::Hdr => ColorDesc::Bt2020Pq,
		};

		let encoder = match encoder_backend {
			ResolvedVideoEncoderBackend::Vulkan => {
				let pixel_format = match ctx.chroma_sampling_type {
					VideoChromaSampling::Yuv420 => PixelFormat::Yuv420,
					VideoChromaSampling::Yuv444 => PixelFormat::Yuv444,
				};
				let pf_color_description = match color_desc {
					ColorDesc::Bt709 => pixelforge::ColorDescription::bt709(),
					ColorDesc::Bt2020Pq => pixelforge::ColorDescription::bt2020_pq(),
				};
				let config = match codec {
					Codec::H264 => EncodeConfig::h264(ctx.width, ctx.height),
					Codec::H265 => EncodeConfig::h265(ctx.width, ctx.height),
					Codec::AV1 => EncodeConfig::av1(ctx.width, ctx.height),
				}
				.with_pixel_format(pixel_format)
				.with_bit_depth(bit_depth)
				.with_color_description(pf_color_description)
				.with_rate_control(RateControlMode::Cbr)
				.with_target_bitrate(ctx.bitrate as u32)
				.with_frame_rate(ctx.fps, 1)
				.with_gop_size(0) // Infinite GOP, we'll request IDR frames manually
				.with_b_frames(0) // No B-frames for low latency (Vulkan Video Encode crashes
				// the proprietary NVIDIA driver with B-frames enabled — see git history)
				.with_max_reference_frames(ctx.max_reference_frames)
				.with_virtual_buffer_size_ms(1000 / ctx.fps)
				.with_initial_virtual_buffer_size_ms(0);

				AnyVideoEncoder::Vulkan(Box::new(VulkanEncoder::new(context.clone(), config)?))
			},
			ResolvedVideoEncoderBackend::Nvenc => {
				let nvenc_codec = match ctx.video_format {
					VideoFormat::H264 => ugs_encoders::nvenc::VideoCodec::H264,
					VideoFormat::Hevc => ugs_encoders::nvenc::VideoCodec::Hevc,
					VideoFormat::Av1 => ugs_encoders::nvenc::VideoCodec::Av1,
				};
				let nvenc_chroma = match ctx.chroma_sampling_type {
					VideoChromaSampling::Yuv420 => ugs_encoders::nvenc::ChromaFormat::Yuv420,
					VideoChromaSampling::Yuv444 => ugs_encoders::nvenc::ChromaFormat::Yuv444,
				};
				let nvenc_bit_depth = match ctx.dynamic_range {
					VideoDynamicRange::Sdr => ugs_encoders::nvenc::BitDepth::Eight,
					VideoDynamicRange::Hdr => ugs_encoders::nvenc::BitDepth::Ten,
				};
				let nvenc_color = match color_desc {
					ColorDesc::Bt709 => ugs_encoders::nvenc::ColorDescription::Bt709,
					ColorDesc::Bt2020Pq => ugs_encoders::nvenc::ColorDescription::Bt2020Pq,
				};
				let inner = ugs_encoders::nvenc::NvencEncoder::new(
					nvenc_codec,
					ctx.width,
					ctx.height,
					ctx.fps,
					ctx.bitrate as u32,
					nvenc_chroma,
					nvenc_bit_depth,
					nvenc_color,
					ctx.max_reference_frames,
				)?;
				AnyVideoEncoder::Nvenc(NvencEncoderAdapter::new(inner))
			},
		};

		Ok((context, convert_backend, importer, encoder))
	}

	#[allow(clippy::too_many_arguments)]
	#[allow(clippy::too_many_arguments)]
	fn run_encoding_loop(
		&self,
		frame_rx: std::sync::mpsc::Receiver<ExportedFrame>,
		context: VideoContext,
		convert_backend: ResolvedVideoConvertBackend,
		mut importer: AnyFrameImporter,
		mut encoder: AnyVideoEncoder,
		packet_tx: mpsc::Sender<ShardBatch>,
		mut idr_frame_request_rx: broadcast::Receiver<()>,
		mut reset_request_rx: broadcast::Receiver<()>,
		stop_session_manager: ShutdownManager<SessionShutdownReason>,
		hdr_metadata_tx: watch::Sender<HdrModeState>,
		stats_tx: tokio::sync::broadcast::Sender<FrameStats>,
	) -> Result<(), String> {
		let ctx = &self.context;

		let mut packetizer = Packetizer::new(ctx.encrypt_video, self.keys_rx.clone());
		packetizer.warm_up(self.config.fec_percentage, ctx.minimum_fec_packets);
		let mut sequence_number = 0u32;
		let mut frame_number = 0u32;

		// Determine output YUV format based on chroma sampling and dynamic range.
		let output_format = match (ctx.chroma_sampling_type, ctx.dynamic_range) {
			(VideoChromaSampling::Yuv420, VideoDynamicRange::Sdr) => OutputFormat::NV12,
			(VideoChromaSampling::Yuv420, VideoDynamicRange::Hdr) => OutputFormat::P010,
			(VideoChromaSampling::Yuv444, VideoDynamicRange::Sdr) => OutputFormat::YUV444,
			(VideoChromaSampling::Yuv444, VideoDynamicRange::Hdr) => OutputFormat::YUV444P10,
		};

		// Color converter will be initialized on first frame.
		let mut color_converter: Option<AnyFrameConverter> = None;

		// NVENC zero-copy: one CUDA context for the pipeline's lifetime, plus the
		// converter's output buffer imported into CUDA (re-imported whenever the
		// converter itself is recreated below, since a new converter means a new
		// underlying Vulkan buffer/fd).
		let cuda_context = if matches!(encoder.input_kind(), EncoderInputKind::CudaZeroCopy) {
			match ugs_encoders::nvenc::cuda::CudaContext::new(0) {
				Ok(ctx) => Some(Rc::new(ctx)),
				Err(e) => return Err(format!("Failed to create CUDA context for NVENC zero-copy: {e}")),
			}
		} else {
			None
		};
		let mut cuda_vulkan_buffer: Option<ugs_encoders::nvenc::cuda::CudaVulkanBuffer> = None;

		// Encoding loop - receives frames from compositor.
		let frame_interval = std::time::Duration::from_secs_f64(1.0 / ctx.fps as f64);
		let mut last_frame_time = std::time::Instant::now();

		// Whether at least one frame has been encoded (for IDR re-encode).
		let mut has_encoded = false;

		// Rolling latency statistics for periodic summary.
		let mut latency_samples: Vec<LatencySample> = Vec::with_capacity(512);
		let mut last_summary_time = std::time::Instant::now();

		// Track the last HDR mode state sent to the control stream.
		let mut last_hdr_state = HdrModeState {
			enabled: ctx.dynamic_range == VideoDynamicRange::Hdr,
			metadata: None,
		};

		// Track the encoder's current VUI color description, initialized
		// to match what the encoder was created with. When the required
		// color_desc differs, we call set_color_description() to update
		// the SPS/sequence header.
		let mut encoder_color_desc: Option<ColorDesc> = Some(match ctx.dynamic_range {
			VideoDynamicRange::Sdr => ColorDesc::Bt709,
			VideoDynamicRange::Hdr => ColorDesc::Bt2020Pq,
		});

		while !stop_session_manager.is_shutdown_triggered() {
			let mut pending_idr = false;

			// Drain any pending stream-reset requests (client reconnect/resume).
			//
			// Moonlight starts every (re)connected session with its frame counter at 1
			// and waits for an IDR. Because we keep the pipeline running across a resume,
			// `frame_number` keeps climbing, so a reconnecting client would see the first
			// frame's index as a huge jump from its expected 1 — counted as ~100% frame
			// loss within its sampling window, which immediately trips CONN_STATUS_POOR
			// ("Your network connection isn't performing well"). Reset the frame and RTP
			// sequence counters and force an IDR so the resumed client sees a clean stream
			// starting from frame 1.
			let mut pending_reset = false;
			loop {
				match reset_request_rx.try_recv() {
					Ok(()) => pending_reset = true,
					Err(broadcast::error::TryRecvError::Lagged(_)) => pending_reset = true,
					Err(broadcast::error::TryRecvError::Closed | broadcast::error::TryRecvError::Empty) => break,
				}
			}
			if pending_reset {
				tracing::info!("Resetting video frame counter for resumed client and forcing IDR.");
				frame_number = 0;
				sequence_number = 0;
				encoder.request_idr();
				pending_idr = true;
			}

			// Drain any pending IDR requests.
			loop {
				match idr_frame_request_rx.try_recv() {
					Ok(()) => {
						tracing::debug!("IDR frame requested");
						encoder.request_idr();
						pending_idr = true;
					},
					Err(broadcast::error::TryRecvError::Lagged(n)) => {
						tracing::debug!("IDR frame channel lagged by {n} messages.");
						encoder.request_idr();
						pending_idr = true;
					},
					Err(broadcast::error::TryRecvError::Closed | broadcast::error::TryRecvError::Empty) => break,
				}
			}

			// Try to receive a frame from compositor (with timeout).
			let received_frame = match frame_rx.recv_timeout(frame_interval) {
				Ok(frame) => Some(frame),
				Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
					// No frame received within timeout.
					// If we have a pending IDR request and have encoded before,
					// re-encode the encoder's input image (still contains the
					// last frame's data after color conversion). Only possible
					// for the Vulkan backend, which retains its converted input
					// image between frames; NVENC has no such cached surface,
					// so the pending IDR is instead applied to the next real
					// frame that arrives.
					if pending_idr && has_encoded {
						if let Some(image) = encoder.vulkan_input_image() {
							tracing::debug!("Re-encoding last frame for IDR request (no re-import)");
							let encode_result = encoder.encode(EncoderInput::VulkanImage(image));
							if let Ok(packets) = encode_result {
								for packet in packets {
									// Use current time as frame_created_at for re-encoded IDR (no actual frame)
									if let Err(()) = self.send_packet(
										&packet,
										&packet_tx,
										&mut packetizer,
										&mut frame_number,
										&mut sequence_number,
										std::time::Instant::now(),
									) {
										tracing::warn!("Failed to send IDR re-encode packet");
									}
								}
							}
						} else {
							tracing::trace!(
								"No cached frame available to re-encode for a forced IDR on this backend; will apply on next frame."
							);
						}
					}
					if !pending_idr && last_frame_time.elapsed() > std::time::Duration::from_secs(5) {
						tracing::warn!("No frames received for 5 seconds");
						last_frame_time = std::time::Instant::now();
					}
					None
				},
				Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
					tracing::debug!("Frame channel disconnected - compositor stopped");
					break;
				},
			};

			if let Some(frame) = received_frame {
				let t1_received = std::time::Instant::now();

				tracing::trace!(
					"Received frame: format=0x{:08X}, modifier={:#x}, {}x{}, planes={}",
					frame.format,
					frame.modifier,
					frame.width,
					frame.height,
					frame.planes.len()
				);

				// Import the DMA-BUF (reuses cached VkImage for known DMA-BUF fds).
				let imported = match importer.import_or_reuse(&frame) {
					Ok(imported) => imported,
					Err(e) => {
						tracing::warn!("Failed to import DMA-BUF: {e}");
						frame.consumed.store(true, Ordering::Release);
						continue;
					},
				};

				let t2_imported = std::time::Instant::now();

				// Recreate the converter if the input format changed (e.g. GBM pool
				// ABGR2101010 → direct scanout XBGR8888). The converter's image view
				// format must match the source image format.
				if let Some(ref conv) = color_converter {
					if conv.input_format() != imported.input_format {
						tracing::info!(
							"Input format changed from {:?} to {:?}, recreating color converter",
							conv.input_format(),
							imported.input_format,
						);
						color_converter = None;
						// The old converter's Vulkan buffer/fd is gone; the CUDA import
						// of it must be dropped too, not reused against a new buffer.
						cuda_vulkan_buffer = None;
					}
				}

				// Initialize converter if needed.
				let converter = match &mut color_converter {
					Some(conv) => conv,
					None => {
						let (color_space, full_range) = match ctx.dynamic_range {
							VideoDynamicRange::Sdr => (ColorSpace::Bt709, true),
							VideoDynamicRange::Hdr => (ColorSpace::Bt2020, false),
						};
						let mut config =
							ColorConverterConfig::new(ctx.width, ctx.height, imported.input_format, output_format);
						config.color_space = color_space;
						config.full_range = full_range;
						match AnyFrameConverter::new(convert_backend, context.clone(), config) {
							Ok(conv) => {
								color_converter = Some(conv);

								if let Some(ref cuda_ctx) = cuda_context {
									let export_result = color_converter
										.as_ref()
										.unwrap()
										.export_output_buffer_opaque_fd()
										.and_then(|(fd, size)| {
											ugs_encoders::nvenc::cuda::CudaVulkanBuffer::import(
												cuda_ctx.clone(),
												fd,
												size,
											)
											.map_err(|e| format!("CUDA import of Vulkan output buffer failed: {e}"))
										});
									match export_result {
										Ok(buf) => cuda_vulkan_buffer = Some(buf),
										Err(e) => {
											tracing::warn!("Failed to set up NVENC zero-copy buffer: {e}");
											frame.consumed.store(true, Ordering::Release);
											continue;
										},
									}
								}

								color_converter.as_mut().unwrap()
							},
							Err(e) => {
								tracing::warn!("Failed to create color converter: {e}");
								frame.consumed.store(true, Ordering::Release);
								continue;
							},
						}
					},
				};

				// In HDR mode, select per-frame color space and encoder VUI
				// based on the frame's actual color space. SDR frames are
				// encoded as BT.709 and HDR frames as BT.2020+PQ, with
				// dynamic VUI switching in the encoder.
				if ctx.dynamic_range == VideoDynamicRange::Hdr {
					let frame_cs = frame.color_space;
					// `sdr_white_nits` only matters for the scRGB path: per IEC 61966-2-2,
					// scRGB 1.0 == 80 cd/m². The other paths ignore it.
					let (cs, full_range, color_desc, sdr_white_nits) = match frame_cs {
						FrameColorSpace::Srgb => (ColorSpace::Bt709, true, ColorDesc::Bt709, BT2408_SDR_REFERENCE_NITS),
						FrameColorSpace::Bt2020Pq => (
							ColorSpace::Bt2020,
							false,
							ColorDesc::Bt2020Pq,
							BT2408_SDR_REFERENCE_NITS,
						),
						FrameColorSpace::ScrgbLinear => (
							ColorSpace::Bt709LinearToBt2020Pq,
							false,
							ColorDesc::Bt2020Pq,
							SCRGB_REFERENCE_WHITE_NITS,
						),
					};

					// Switch encoder VUI first. Only update the converter if
					// the encoder switch succeeds, so that the converter's
					// color space stays in sync with the encoder's VUI.
					if encoder_color_desc != Some(color_desc) {
						tracing::info!(
							"Switching encoder color description to {color_desc:?} (frame_cs: {frame_cs:?})"
						);
						match encoder.set_color_description(color_desc) {
							Ok(()) => {
								encoder_color_desc = Some(color_desc);
								converter.set_color_space(cs);
								converter.set_full_range(full_range);
								converter.set_sdr_reference_white_nits(sdr_white_nits);
							},
							Err(e) => return Err(format!("Failed to update encoder color description: {e}")),
						}
					} else {
						converter.set_color_space(cs);
						converter.set_full_range(full_range);
						converter.set_sdr_reference_white_nits(sdr_white_nits);
					}
				}

				// Convert to YUV, in whichever shape the active encoder backend needs.
				let is_hdr_active = encoder_color_desc == Some(ColorDesc::Bt2020Pq);
				let hdr_metadata_for_nvenc = is_hdr_active.then(|| {
					let m = last_hdr_state.metadata.unwrap_or_else(HdrMetadata::fallback);
					ugs_encoders::nvenc::HdrStaticMetadata {
						display_primaries: m.display_primaries,
						white_point: m.white_point,
						max_luminance: m.max_luminance,
						min_luminance: m.min_luminance,
						max_cll: m.max_cll,
						max_fall: m.max_fall,
					}
				});

				let input = match encoder.input_kind() {
					EncoderInputKind::VulkanImage => {
						let target = encoder
							.vulkan_input_image()
							.expect("Vulkan encoder backend must expose an input image");
						if let Err(e) = converter.convert_to_image(&imported, target) {
							frame.consumed.store(true, Ordering::Release);
							match e {
								ConvertError::DeviceLost(msg) => {
									return Err(format!("GPU color conversion failed: {msg}"))
								},
								ConvertError::Recoverable(msg) => {
									tracing::warn!("GPU color conversion failed: {msg}");
									continue;
								},
							}
						}
						EncoderInput::VulkanImage(target)
					},
					EncoderInputKind::CudaZeroCopy => {
						if let Err(e) = converter.convert_to_device(&imported) {
							frame.consumed.store(true, Ordering::Release);
							match e {
								ConvertError::DeviceLost(msg) => {
									return Err(format!("GPU color conversion failed: {msg}"))
								},
								ConvertError::Recoverable(msg) => {
									tracing::warn!("GPU color conversion failed: {msg}");
									continue;
								},
							}
						}
						let Some(cuda_buffer) = cuda_vulkan_buffer.as_ref() else {
							// Set up alongside the converter above; reaching this
							// means that setup failed and already `continue`d.
							frame.consumed.store(true, Ordering::Release);
							tracing::warn!("NVENC zero-copy buffer unexpectedly missing; skipping frame");
							continue;
						};
						EncoderInput::CudaZeroCopy {
							cuda_buffer,
							hdr_metadata: hdr_metadata_for_nvenc,
						}
					},
				};

				// The DMA-BUF content has been read by the converter — signal
				// the compositor that this GBM buffer is free.
				frame.consumed.store(true, Ordering::Release);

				// Forward HDR mode state changes to the control stream.
				// In HDR sessions, `enabled` reflects whether the current
				// frame is encoded as BT.2020+PQ (true) or BT.709 (false).
				if ctx.dynamic_range == VideoDynamicRange::Hdr {
					let new_state = HdrModeState {
						enabled: is_hdr_active,
						metadata: frame.hdr_metadata,
					};
					if new_state != last_hdr_state {
						tracing::info!(
							"HDR mode state changed: enabled={}, metadata={}",
							new_state.enabled,
							if new_state.metadata.is_some() {
								"present"
							} else {
								"none"
							}
						);
						last_hdr_state = new_state.clone();
						let _ = hdr_metadata_tx.send(new_state);
					}
				}

				let t3_converted = std::time::Instant::now();

				// Encode the converted frame.
				let is_vulkan_backend = matches!(encoder.input_kind(), EncoderInputKind::VulkanImage);
				let encode_result = encoder.encode(input);

				let t4_encoded = std::time::Instant::now();

				// Process encoded packets.
				let mut packetize_dur = std::time::Duration::ZERO;
				let mut send_dur = std::time::Duration::ZERO;
				let mut encoded_bytes = 0usize;
				let mut is_key_frame = false;
				match encode_result {
					Ok(packets) => {
						for mut packet in packets {
							// Inject HDR metadata into the bitstream on key frames,
							// but only when encoding as BT.2020+PQ (HDR frames), and
							// only for the Vulkan backend — NVENC attaches HDR10
							// mastering-display/CLL metadata as AVFrame side data at
							// encode time instead (FFmpeg's *_nvenc encoders emit the
							// SEI/metadata themselves from that).
							if is_vulkan_backend && packet.is_key_frame && is_hdr_active {
								// Fall back to default HDR10 metadata when the content provides
								// none (e.g. scRGB swapchains carry no mastering metadata), so the
								// bitstream stays consistent with the control-stream HDR metadata,
								// which also falls back to `HdrMetadata::fallback`.
								let m = last_hdr_state.metadata.unwrap_or_else(HdrMetadata::fallback);
								packet.data =
									ugs_encoders::hdr_sei::inject_hdr_metadata(&packet.data, &m, ctx.video_format);
							}

							encoded_bytes += packet.data.len();
							is_key_frame |= packet.is_key_frame;

							let (p, s) = match self.send_packet(
								&packet,
								&packet_tx,
								&mut packetizer,
								&mut frame_number,
								&mut sequence_number,
								frame.created_at,
							) {
								Ok(durations) => durations,
								Err(()) => {
									tracing::warn!("Failed to send encoded packet");
									return Err("Failed to send packet".to_string());
								},
							};
							packetize_dur += p;
							send_dur += s;
						}
					},
					Err(EncodeError::DeviceLost(msg)) => {
						return Err(format!("Failed to encode frame: {msg}"));
					},
					Err(EncodeError::Recoverable(msg)) => {
						tracing::warn!("Failed to encode frame: {msg}");
					},
				}

				let t5_done = std::time::Instant::now();

				// Log per-frame latency breakdown.
				let channel_wait = t1_received.duration_since(frame.created_at);
				let import_dur = t2_imported.duration_since(t1_received);
				let convert_dur = t3_converted.duration_since(t2_imported);
				let encode_dur = t4_encoded.duration_since(t3_converted);
				let total = t5_done.duration_since(frame.created_at);

				tracing::trace!(
					channel_wait_us = channel_wait.as_micros() as u64,
					import_us = import_dur.as_micros() as u64,
					convert_us = convert_dur.as_micros() as u64,
					encode_us = encode_dur.as_micros() as u64,
					packetize_us = packetize_dur.as_micros() as u64,
					send_us = send_dur.as_micros() as u64,
					total_us = total.as_micros() as u64,
					"Frame latency breakdown"
				);

				// Warn on spike frames (total > frame interval) so they stand out in logs.
				let frame_interval_us = 1_000_000 / ctx.fps as u128;
				if self.config.log_frame_spikes && total.as_micros() > frame_interval_us {
					tracing::warn!(
						total_us = total.as_micros() as u64,
						channel_us = channel_wait.as_micros() as u64,
						import_us = import_dur.as_micros() as u64,
						convert_us = convert_dur.as_micros() as u64,
						encode_us = encode_dur.as_micros() as u64,
						packetize_us = packetize_dur.as_micros() as u64,
						send_us = send_dur.as_micros() as u64,
						encoded_bytes,
						is_key_frame,
						buffer_index = frame.buffer_index,
						"SPIKE: frame latency exceeds {}us",
						frame_interval_us
					);
				}

				latency_samples.push(LatencySample {
					channel_wait,
					import: import_dur,
					convert: convert_dur,
					encode: encode_dur,
					packetize: packetize_dur,
					send: send_dur,
					total,
					encoded_bytes,
					is_key_frame,
				});

				let _ = stats_tx.send(FrameStats {
					channel_wait,
					import: import_dur,
					convert: convert_dur,
					encode: encode_dur,
					packetize: packetize_dur,
					send: send_dur,
					total,
					encoded_bytes,
					is_key_frame,
				});

				// Periodic summary every 5 seconds.
				if last_summary_time.elapsed() >= std::time::Duration::from_secs(5) && !latency_samples.is_empty() {
					log_latency_summary(&latency_samples, last_summary_time.elapsed());
					latency_samples.clear();
					last_summary_time = std::time::Instant::now();
				}

				if !pending_idr {
					last_frame_time = std::time::Instant::now();
				}

				has_encoded = true;
			}
		}

		// Flush the encoder.
		match encoder.flush() {
			Ok(packets) => {
				for packet in packets {
					// Use current time as frame_created_at for flush packets (no actual frame)
					let _ = self.send_packet(
						&packet,
						&packet_tx,
						&mut packetizer,
						&mut frame_number,
						&mut sequence_number,
						std::time::Instant::now(),
					);
				}
			},
			Err(e) => {
				tracing::warn!("Failed to flush encoder: {e}");
			},
		}

		Ok(())
	}

	/// Returns `(packetize_duration, send_duration)` on success.
	fn send_packet(
		&self,
		packet: &EncodedPacket,
		packet_tx: &mpsc::Sender<ShardBatch>,
		packetizer: &mut Packetizer,
		frame_number: &mut u32,
		sequence_number: &mut u32,
		frame_created_at: std::time::Instant,
	) -> Result<(std::time::Duration, std::time::Duration), ()> {
		let ctx = &self.context;

		debug_dump_video(&packet.data);

		// Calculate RTP timestamp from PTS (convert to 90kHz clock)
		let rtp_timestamp = (packet.pts * 90000 / ctx.fps as u64) as u32;

		tracing::trace!(
			"Sending packet: size={}, keyframe={}, pts={}",
			packet.data.len(),
			packet.is_key_frame,
			packet.pts
		);

		*frame_number += 1;

		let t_start = std::time::Instant::now();

		// Calculate frame processing latency (capture to packetization) in 100µs units (1/10 ms)
		// Clamp to u16::MAX to prevent overflow (~6.55 seconds max)
		let processing_latency = t_start.duration_since(frame_created_at);
		let latency_100us = std::cmp::min((processing_latency.as_micros() / 100) as u16, u16::MAX);

		let shards = packetizer.packetize(
			&packet.data,
			packet.is_key_frame,
			ctx.packet_size,
			ctx.minimum_fec_packets,
			self.config.fec_percentage,
			*frame_number,
			sequence_number,
			rtp_timestamp,
			latency_100us,
		)?;

		let t_packetized = std::time::Instant::now();

		if packet_tx.blocking_send(shards).is_err() {
			tracing::debug!("Couldn't send packet batch, video packet channel closed.");
			return Err(());
		}

		let t_sent = std::time::Instant::now();

		Ok((t_packetized - t_start, t_sent - t_packetized))
	}
}

#[cfg(test)]
#[path = "../../tests/video_pipeline.rs"]
mod tests;

/// Debug aid: when `UGS_DEBUG_DUMP_VIDEO` names a file, every encoded video packet is appended
/// to it as a raw elementary stream (decodable with e.g. `ffmpeg -i <file> out.png`), to inspect
/// exactly what is sent to clients without needing one that can show it.
fn debug_dump_video(data: &[u8]) {
	use std::io::Write;
	static DUMP: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> = std::sync::OnceLock::new();
	let dump = DUMP.get_or_init(|| {
		let path = std::env::var_os("UGS_DEBUG_DUMP_VIDEO")?;
		match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
			Ok(file) => {
				tracing::warn!("Dumping encoded video to {}", path.to_string_lossy());
				Some(std::sync::Mutex::new(file))
			},
			Err(e) => {
				tracing::warn!("Can't open video dump file {}: {e}", path.to_string_lossy());
				None
			},
		}
	});
	if let Some(file) = dump {
		let _ = file.lock().unwrap().write_all(data);
	}
}
