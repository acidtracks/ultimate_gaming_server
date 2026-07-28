//! Minimal FFmpeg/NVENC video encoder wrapper.
//!
//! Encode-only: opens an `h264_nvenc`/`hevc_nvenc`/`av1_nvenc` encoder backed by a CUDA
//! hardware-frames context, and uploads system-memory YUV frames into it via
//! `av_hwframe_transfer_data` (FFmpeg performs the host→device copy internally — this crate
//! never touches the raw CUDA driver API).

use std::ffi::{c_void, CStr};
use std::ptr;

use rusty_ffmpeg::ffi;

/// Align a byte size up to a multiple of 4, matching pixelforge's own plane alignment
/// (`VkBufferImageCopy::bufferOffset` texel block alignment requirement) so buffer layouts
/// produced by `pixelforge::ColorConverter::convert_to_buffer()` line up exactly.
const fn align4(size: usize) -> usize {
	(size + 3) & !3
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
	H264,
	Hevc,
	Av1,
}

impl VideoCodec {
	fn encoder_name(self) -> &'static CStr {
		match self {
			VideoCodec::H264 => c"h264_nvenc",
			VideoCodec::Hevc => c"hevc_nvenc",
			VideoCodec::Av1 => c"av1_nvenc",
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromaFormat {
	Yuv420,
	Yuv444,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitDepth {
	Eight,
	Ten,
}

/// VUI color description. Mirrors the two variants `ugs-encoders` actually uses
/// (SDR/BT.709 and HDR10/BT.2020+PQ) without depending on `ugs-encoders` or `pixelforge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorDescription {
	Bt709,
	Bt2020Pq,
}

/// Static HDR10 mastering-display / content-light-level metadata.
///
/// Field shapes and units mirror `ugs-encoders`'s `HdrMetadata` (SEI D.2.28/D.2.35 units)
/// exactly, so the caller can copy fields over 1:1.
#[derive(Debug, Clone, Copy)]
pub struct HdrStaticMetadata {
	/// CIE 1931 xy chromaticity coords of color primaries (r, g, b order), in 0.00002 units.
	pub display_primaries: [(u16, u16); 3],
	/// White point (CIE 1931 xy), in 0.00002 units.
	pub white_point: (u16, u16),
	/// Maximum luminance in 0.0001 cd/m² units.
	pub max_luminance: u32,
	/// Minimum luminance in 0.0001 cd/m² units.
	pub min_luminance: u32,
	/// Maximum content light level in cd/m² (nits).
	pub max_cll: u16,
	/// Maximum frame-average light level in cd/m² (nits).
	pub max_fall: u16,
}

pub struct EncodedPacket {
	pub data: Vec<u8>,
	pub is_key_frame: bool,
	pub pts: u64,
}

fn cuda_pix_fmt(chroma: ChromaFormat, bit_depth: BitDepth) -> ffi::AVPixelFormat {
	match (chroma, bit_depth) {
		(ChromaFormat::Yuv420, BitDepth::Eight) => ffi::AV_PIX_FMT_NV12,
		(ChromaFormat::Yuv420, BitDepth::Ten) => ffi::AV_PIX_FMT_P010LE,
		(ChromaFormat::Yuv444, BitDepth::Eight) => ffi::AV_PIX_FMT_NV24,
		(ChromaFormat::Yuv444, BitDepth::Ten) => ffi::AV_PIX_FMT_P410LE,
	}
}

/// Byte offset and per-plane linesize (stride) for the semi-planar YUV layouts produced by
/// `pixelforge::ColorConverter::convert_to_buffer()`. Returns `(y_linesize, y_offset,
/// uv_linesize, uv_offset)`.
fn plane_layout(chroma: ChromaFormat, bit_depth: BitDepth, width: u32, height: u32) -> (i32, usize, i32, usize) {
	let w = width as usize;
	let h = height as usize;
	let pixel_count = w * h;
	match (chroma, bit_depth) {
		// NV12: Y (w bytes/row) then interleaved UV at half res (w bytes/row).
		(ChromaFormat::Yuv420, BitDepth::Eight) => (w as i32, 0, w as i32, pixel_count),
		// P010LE: Y (w*2 bytes/row, 16-bit samples) then interleaved UV at half res (w*2 bytes/row).
		(ChromaFormat::Yuv420, BitDepth::Ten) => {
			let y_size = pixel_count * 2;
			((w * 2) as i32, 0, (w * 2) as i32, y_size)
		},
		// NV24 (pixelforge YUV444): Y plane aligned to 4 bytes, then interleaved UV at full res.
		(ChromaFormat::Yuv444, BitDepth::Eight) => {
			let y_size = align4(pixel_count);
			(w as i32, 0, (w * 2) as i32, y_size)
		},
		// P410LE (pixelforge YUV444P10): Y plane (16-bit samples) aligned to 4 bytes, then
		// interleaved UV at full res, 16-bit samples.
		(ChromaFormat::Yuv444, BitDepth::Ten) => {
			let y_size = align4(pixel_count * 2);
			((w * 2) as i32, 0, (w * 4) as i32, y_size)
		},
	}
}

fn color_primaries(desc: ColorDescription) -> ffi::AVColorPrimaries {
	match desc {
		ColorDescription::Bt709 => ffi::AVCOL_PRI_BT709,
		ColorDescription::Bt2020Pq => ffi::AVCOL_PRI_BT2020,
	}
}

fn color_trc(desc: ColorDescription) -> ffi::AVColorTransferCharacteristic {
	match desc {
		ColorDescription::Bt709 => ffi::AVCOL_TRC_BT709,
		ColorDescription::Bt2020Pq => ffi::AVCOL_TRC_SMPTE2084,
	}
}

fn color_space(desc: ColorDescription) -> ffi::AVColorSpace {
	match desc {
		ColorDescription::Bt709 => ffi::AVCOL_SPC_BT709,
		ColorDescription::Bt2020Pq => ffi::AVCOL_SPC_BT2020_NCL,
	}
}

unsafe fn av_opt_set_str(obj: *mut c_void, name: &CStr, value: &CStr) -> Result<(), String> {
	let ret = ffi::av_opt_set(obj, name.as_ptr(), value.as_ptr(), 0);
	if ret < 0 {
		return Err(format!("av_opt_set({:?}, {:?}) failed: {ret}", name, value));
	}
	Ok(())
}

/// Check whether NVENC encoding is actually usable on this system: the encoder must be
/// compiled into the linked FFmpeg *and* a CUDA device context must be creatable (i.e. an
/// NVIDIA GPU + driver is actually present and working).
pub fn is_available() -> bool {
	let encoder = unsafe { ffi::avcodec_find_encoder_by_name(VideoCodec::H264.encoder_name().as_ptr()) };
	if encoder.is_null() {
		return false;
	}

	let mut device_ctx: *mut ffi::AVBufferRef = ptr::null_mut();
	let ret = unsafe {
		ffi::av_hwdevice_ctx_create(
			&mut device_ctx,
			ffi::AV_HWDEVICE_TYPE_CUDA,
			ptr::null(),
			ptr::null_mut(),
			0,
		)
	};
	if ret < 0 {
		return false;
	}
	unsafe { ffi::av_buffer_unref(&mut device_ctx) };
	true
}

pub struct NvencEncoder {
	codec_ctx: *mut ffi::AVCodecContext,
	hw_frames_ctx: *mut ffi::AVBufferRef,
	packet: *mut ffi::AVPacket,
	width: u32,
	height: u32,
	chroma: ChromaFormat,
	bit_depth: BitDepth,
	sw_pix_fmt: ffi::AVPixelFormat,
	pts: i64,
	pending_idr: bool,
}

// Raw FFmpeg/CUDA pointers are only ever touched from the video pipeline thread that owns
// this encoder; there is no shared mutable access across threads.
unsafe impl Send for NvencEncoder {}

impl NvencEncoder {
	#[allow(clippy::too_many_arguments)]
	pub fn new(
		codec: VideoCodec,
		width: u32,
		height: u32,
		fps: u32,
		bitrate: u32,
		chroma: ChromaFormat,
		bit_depth: BitDepth,
		color: ColorDescription,
		max_reference_frames: u32,
	) -> Result<Self, String> {
		unsafe {
			let encoder = ffi::avcodec_find_encoder_by_name(codec.encoder_name().as_ptr());
			if encoder.is_null() {
				return Err(format!(
					"NVENC encoder {:?} not found in linked FFmpeg",
					codec.encoder_name()
				));
			}

			let codec_ctx = ffi::avcodec_alloc_context3(encoder);
			if codec_ctx.is_null() {
				return Err("avcodec_alloc_context3 failed".to_string());
			}

			let mut device_ctx: *mut ffi::AVBufferRef = ptr::null_mut();
			let ret = ffi::av_hwdevice_ctx_create(
				&mut device_ctx,
				ffi::AV_HWDEVICE_TYPE_CUDA,
				ptr::null(),
				ptr::null_mut(),
				0,
			);
			if ret < 0 {
				ffi::avcodec_free_context(&mut (codec_ctx as *mut _));
				return Err(format!("av_hwdevice_ctx_create(CUDA) failed: {ret}"));
			}

			let hw_frames_ref = ffi::av_hwframe_ctx_alloc(device_ctx);
			if hw_frames_ref.is_null() {
				ffi::av_buffer_unref(&mut { device_ctx });
				ffi::avcodec_free_context(&mut (codec_ctx as *mut _));
				return Err("av_hwframe_ctx_alloc failed".to_string());
			}
			// `av_hwframe_ctx_alloc` takes its own reference to `device_ctx`; drop ours.
			ffi::av_buffer_unref(&mut { device_ctx });

			let sw_pix_fmt = cuda_pix_fmt(chroma, bit_depth);
			{
				let frames_ctx = &mut *((*hw_frames_ref).data as *mut ffi::AVHWFramesContext);
				frames_ctx.format = ffi::AV_PIX_FMT_CUDA;
				frames_ctx.sw_format = sw_pix_fmt;
				frames_ctx.width = width as i32;
				frames_ctx.height = height as i32;
				frames_ctx.initial_pool_size = 2;
			}
			let ret = ffi::av_hwframe_ctx_init(hw_frames_ref);
			if ret < 0 {
				let mut hw_frames_ref = hw_frames_ref;
				ffi::av_buffer_unref(&mut hw_frames_ref);
				ffi::avcodec_free_context(&mut (codec_ctx as *mut _));
				return Err(format!(
					"av_hwframe_ctx_init failed (pixel format {sw_pix_fmt} unsupported by this GPU/driver?): {ret}"
				));
			}

			let ctx = &mut *codec_ctx;
			ctx.width = width as i32;
			ctx.height = height as i32;
			ctx.time_base = ffi::AVRational {
				num: 1,
				den: fps as i32,
			};
			ctx.framerate = ffi::AVRational {
				num: fps as i32,
				den: 1,
			};
			ctx.pix_fmt = ffi::AV_PIX_FMT_CUDA;
			ctx.bit_rate = bitrate as i64;
			ctx.rc_max_rate = bitrate as i64;
			// VBV buffer sized to exactly one frame's bit budget (bitrate/fps) — the
			// tightest window that still lets the encoder do anything, forcing it to
			// react immediately to a complex frame instead of letting bits accumulate
			// across frames before correcting. Was 2 frames; tightened after observing
			// occasional oversized frames overwhelm the FEC margin under bursty content
			// (Hades particle effects) that the looser buffer let through.
			ctx.rc_buffer_size = (bitrate / fps.max(1)) as i32;
			ctx.gop_size = i32::MAX;
			ctx.max_b_frames = 0;
			ctx.refs = max_reference_frames.max(1) as i32;
			ctx.color_primaries = color_primaries(color);
			ctx.color_trc = color_trc(color);
			ctx.colorspace = color_space(color);
			ctx.color_range = ffi::AVCOL_RANGE_MPEG;
			ctx.hw_frames_ctx = ffi::av_buffer_ref(hw_frames_ref);

			av_opt_set_str(ctx.priv_data, c"preset", c"p1")?;
			av_opt_set_str(ctx.priv_data, c"tune", c"ull")?;
			av_opt_set_str(ctx.priv_data, c"rc", c"cbr")?;
			av_opt_set_str(ctx.priv_data, c"zerolatency", c"1")?;
			// Without this, forcing a keyframe mid-stream (pict_type=I / AV_FRAME_FLAG_KEY)
			// can be silently downgraded to a plain intra frame instead of a true IDR that
			// resets the decoder's reference state — observed as: forced-keyframe requests
			// are accepted and processed, but never actually produce an AV_PKT_FLAG_KEY
			// packet, so a client that lost sync never gets anything it can resync on.
			av_opt_set_str(ctx.priv_data, c"forced-idr", c"1")?;

			let ret = ffi::avcodec_open2(codec_ctx, encoder, ptr::null_mut());
			if ret < 0 {
				let mut hw_frames_ref = hw_frames_ref;
				ffi::av_buffer_unref(&mut hw_frames_ref);
				ffi::avcodec_free_context(&mut (codec_ctx as *mut _));
				return Err(format!("avcodec_open2 failed: {ret}"));
			}

			let packet = ffi::av_packet_alloc();
			if packet.is_null() {
				let mut hw_frames_ref = hw_frames_ref;
				ffi::av_buffer_unref(&mut hw_frames_ref);
				ffi::avcodec_free_context(&mut (codec_ctx as *mut _));
				return Err("av_packet_alloc failed".to_string());
			}

			Ok(Self {
				codec_ctx,
				hw_frames_ctx: hw_frames_ref,
				packet,
				width,
				height,
				chroma,
				bit_depth,
				sw_pix_fmt,
				pts: 0,
				pending_idr: true,
			})
		}
	}

	pub fn request_idr(&mut self) {
		self.pending_idr = true;
	}

	/// Switch the encoder's VUI color description. Takes effect on the next frame, which is
	/// also forced to be an IDR so the new SPS/VUI is transmitted immediately.
	pub fn set_color_description(&mut self, color: ColorDescription) -> Result<(), String> {
		unsafe {
			let ctx = &mut *self.codec_ctx;
			ctx.color_primaries = color_primaries(color);
			ctx.color_trc = color_trc(color);
			ctx.colorspace = color_space(color);
		}
		self.pending_idr = true;
		Ok(())
	}

	/// Encode one frame of raw YUV bytes (semi-planar layout matching
	/// `pixelforge::ColorConverter::convert_to_buffer()`'s output for the same chroma/bit-depth
	/// combination this encoder was created with).
	pub fn encode(
		&mut self,
		yuv: &[u8],
		hdr_metadata: Option<HdrStaticMetadata>,
	) -> Result<Vec<EncodedPacket>, String> {
		let (y_linesize, y_offset, uv_linesize, uv_offset) =
			plane_layout(self.chroma, self.bit_depth, self.width, self.height);

		unsafe {
			let sw_frame = ffi::av_frame_alloc();
			if sw_frame.is_null() {
				return Err("av_frame_alloc failed".to_string());
			}
			let sw_frame_guard = FrameGuard(sw_frame);

			{
				let f = &mut *sw_frame;
				f.width = self.width as i32;
				f.height = self.height as i32;
				f.format = self.sw_pix_fmt;
				// SAFETY: `av_hwframe_transfer_data` only reads from the source frame when
				// transferring host -> device; the borrowed `yuv` slice outlives this call.
				let base = yuv.as_ptr() as *mut u8;
				f.data[0] = base.add(y_offset);
				f.linesize[0] = y_linesize;
				f.data[1] = base.add(uv_offset);
				f.linesize[1] = uv_linesize;
			}

			let hw_frame = ffi::av_frame_alloc();
			if hw_frame.is_null() {
				return Err("av_frame_alloc (hw) failed".to_string());
			}
			let hw_frame_guard = FrameGuard(hw_frame);

			{
				let f = &mut *hw_frame;
				f.hw_frames_ctx = ffi::av_buffer_ref(self.hw_frames_ctx);
			}
			let ret = ffi::av_hwframe_get_buffer(self.hw_frames_ctx, hw_frame, 0);
			if ret < 0 {
				return Err(format!("av_hwframe_get_buffer failed: {ret}"));
			}

			let ret = ffi::av_hwframe_transfer_data(hw_frame, sw_frame, 0);
			if ret < 0 {
				return Err(format!("av_hwframe_transfer_data failed: {ret}"));
			}

			{
				let f = &mut *hw_frame;
				f.pts = self.pts;
				if self.pending_idr {
					// Set both the legacy (pict_type) and current (AVFrame.flags)
					// force-keyframe signaling — FFmpeg has been migrating encoders from
					// the former to the latter, and which one h265_nvenc actually honors
					// has been unreliable across versions; setting both is cheap and safe.
					f.pict_type = ffi::AV_PICTURE_TYPE_I;
					f.flags |= ffi::AV_FRAME_FLAG_KEY as i32;
				}
			}
			self.pts += 1;

			if self.pending_idr {
				if let Some(m) = hdr_metadata {
					attach_hdr_side_data(hw_frame, m)?;
				}
			}
			self.pending_idr = false;

			let ret = ffi::avcodec_send_frame(self.codec_ctx, hw_frame);
			drop(sw_frame_guard);
			drop(hw_frame_guard);
			if ret < 0 {
				return Err(format!("avcodec_send_frame failed: {ret}"));
			}

			self.drain_packets()
		}
	}

	/// Encode one frame directly from a CUDA-imported Vulkan buffer (see
	/// `crate::nvenc::cuda::CudaVulkanBuffer`), skipping the host round-trip
	/// `encode()` needs: `av_hwframe_get_buffer` still allocates NVENC's own
	/// pitch-aligned CUDA buffer, but two `cuMemcpy2D` calls (GPU-to-GPU, no
	/// host involvement) fill it directly from `cuda_buffer` instead of a
	/// host→device `av_hwframe_transfer_data` upload.
	pub fn encode_zero_copy(
		&mut self,
		cuda_buffer: &crate::nvenc::cuda::CudaVulkanBuffer,
		hdr_metadata: Option<HdrStaticMetadata>,
	) -> Result<Vec<EncodedPacket>, String> {
		let (y_linesize, y_offset, uv_linesize, uv_offset) =
			plane_layout(self.chroma, self.bit_depth, self.width, self.height);

		unsafe {
			let hw_frame = ffi::av_frame_alloc();
			if hw_frame.is_null() {
				return Err("av_frame_alloc (hw) failed".to_string());
			}
			let hw_frame_guard = FrameGuard(hw_frame);

			{
				let f = &mut *hw_frame;
				f.hw_frames_ctx = ffi::av_buffer_ref(self.hw_frames_ctx);
			}
			let ret = ffi::av_hwframe_get_buffer(self.hw_frames_ctx, hw_frame, 0);
			if ret < 0 {
				return Err(format!("av_hwframe_get_buffer failed: {ret}"));
			}

			let (dst_y_ptr, dst_y_pitch, dst_uv_ptr, dst_uv_pitch) = {
				let f = &*hw_frame;
				(
					f.data[0] as crate::nvenc::cuda::ffi::CUdeviceptr,
					f.linesize[0] as usize,
					f.data[1] as crate::nvenc::cuda::ffi::CUdeviceptr,
					f.linesize[1] as usize,
				)
			};

			let height = self.height as usize;
			// NV12/P010 chroma is subsampled 2x vertically; NV24/P410 chroma
			// is full-resolution — matches `plane_layout`'s own row-count
			// assumptions for each format (see its doc comment).
			let uv_height = match self.chroma {
				ChromaFormat::Yuv420 => height.div_ceil(2),
				ChromaFormat::Yuv444 => height,
			};

			cuda_buffer
				.copy_plane_2d(
					y_offset as u64,
					y_linesize as usize,
					dst_y_ptr,
					dst_y_pitch,
					y_linesize as usize,
					height,
				)
				.map_err(|e| format!("zero-copy Y plane copy failed: {e}"))?;
			cuda_buffer
				.copy_plane_2d(
					uv_offset as u64,
					uv_linesize as usize,
					dst_uv_ptr,
					dst_uv_pitch,
					uv_linesize as usize,
					uv_height,
				)
				.map_err(|e| format!("zero-copy UV plane copy failed: {e}"))?;

			{
				let f = &mut *hw_frame;
				f.pts = self.pts;
				if self.pending_idr {
					// See `encode()`'s identical block for why both fields are set.
					f.pict_type = ffi::AV_PICTURE_TYPE_I;
					f.flags |= ffi::AV_FRAME_FLAG_KEY as i32;
				}
			}
			self.pts += 1;

			if self.pending_idr {
				if let Some(m) = hdr_metadata {
					attach_hdr_side_data(hw_frame, m)?;
				}
			}
			self.pending_idr = false;

			let ret = ffi::avcodec_send_frame(self.codec_ctx, hw_frame);
			drop(hw_frame_guard);
			if ret < 0 {
				return Err(format!("avcodec_send_frame failed: {ret}"));
			}

			self.drain_packets()
		}
	}

	/// Flush the encoder, returning any remaining buffered packets.
	pub fn flush(&mut self) -> Result<Vec<EncodedPacket>, String> {
		unsafe {
			let ret = ffi::avcodec_send_frame(self.codec_ctx, ptr::null());
			if ret < 0 {
				return Err(format!("avcodec_send_frame(flush) failed: {ret}"));
			}
			self.drain_packets()
		}
	}

	unsafe fn drain_packets(&mut self) -> Result<Vec<EncodedPacket>, String> {
		let mut packets = Vec::new();
		loop {
			let ret = ffi::avcodec_receive_packet(self.codec_ctx, self.packet);
			if ret == ffi::AVERROR(ffi::EAGAIN) || ret == ffi::AVERROR_EOF {
				break;
			}
			if ret < 0 {
				return Err(format!("avcodec_receive_packet failed: {ret}"));
			}

			let pkt = &*self.packet;
			let data = std::slice::from_raw_parts(pkt.data, pkt.size as usize).to_vec();
			let is_key_frame = (pkt.flags as u32 & ffi::AV_PKT_FLAG_KEY) != 0;
			let pts = pkt.pts.max(0) as u64;
			ffi::av_packet_unref(self.packet);

			if is_key_frame {
				let dump_len = data.len().min(64);
				tracing::debug!(
					"NVENC keyframe packet: pts={pts} size={} first_{dump_len}_bytes={:02x?}",
					data.len(),
					&data[..dump_len]
				);
			}

			packets.push(EncodedPacket {
				data,
				is_key_frame,
				pts,
			});
		}
		Ok(packets)
	}
}

unsafe fn attach_hdr_side_data(frame: *mut ffi::AVFrame, m: HdrStaticMetadata) -> Result<(), String> {
	let mastering = ffi::av_mastering_display_metadata_create_side_data(frame);
	if mastering.is_null() {
		return Err("av_mastering_display_metadata_create_side_data failed".to_string());
	}
	let md = &mut *mastering;
	for (i, (x, y)) in m.display_primaries.iter().enumerate() {
		md.display_primaries[i][0] = ffi::AVRational {
			num: *x as i32,
			den: 50_000,
		};
		md.display_primaries[i][1] = ffi::AVRational {
			num: *y as i32,
			den: 50_000,
		};
	}
	md.white_point[0] = ffi::AVRational {
		num: m.white_point.0 as i32,
		den: 50_000,
	};
	md.white_point[1] = ffi::AVRational {
		num: m.white_point.1 as i32,
		den: 50_000,
	};
	md.min_luminance = ffi::AVRational {
		num: m.min_luminance as i32,
		den: 10_000,
	};
	md.max_luminance = ffi::AVRational {
		num: m.max_luminance as i32,
		den: 10_000,
	};
	md.has_primaries = 1;
	md.has_luminance = 1;

	let cll = ffi::av_content_light_metadata_create_side_data(frame);
	if cll.is_null() {
		return Err("av_content_light_metadata_create_side_data failed".to_string());
	}
	let cll = &mut *cll;
	cll.MaxCLL = m.max_cll as u32;
	cll.MaxFALL = m.max_fall as u32;

	Ok(())
}

/// Frees an `AVFrame` on drop, including any hw_frames_ctx / buf references it holds.
struct FrameGuard(*mut ffi::AVFrame);

impl Drop for FrameGuard {
	fn drop(&mut self) {
		unsafe { ffi::av_frame_free(&mut self.0) };
	}
}

impl Drop for NvencEncoder {
	fn drop(&mut self) {
		unsafe {
			ffi::av_packet_free(&mut self.packet);
			ffi::av_buffer_unref(&mut self.hw_frames_ctx);
			ffi::avcodec_free_context(&mut self.codec_ctx);
		}
	}
}
