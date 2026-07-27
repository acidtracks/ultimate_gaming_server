//! Video encoder backends.
//!
//! Two backends exist: Vulkan Video Encode (pixelforge) and NVENC (FFmpeg + CUDA, via the
//! [`crate::nvenc`] module). See [`crate::VideoEncoderBackend`] for the
//! config knob.

mod nvenc;
mod vulkan;

pub use nvenc::NvencEncoderAdapter;
pub use vulkan::VulkanEncoder;

use ash::vk;

/// Color description a backend-agnostic caller can request, decoupled from pixelforge's
/// `ColorDescription`/nvenc's `ColorDescription` types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorDesc {
	Bt709,
	Bt2020Pq,
}

/// Which shape of input a backend's `encode()` expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderInputKind {
	/// Vulkan Video Encode: the converter writes directly into `vulkan_input_image()`.
	VulkanImage,
	/// NVENC: the converter's output buffer is imported into CUDA once (see
	/// [`crate::cuda::CudaVulkanBuffer`]) and copied device-to-device into NVENC's frame —
	/// no host round-trip.
	CudaZeroCopy,
}

/// Input handed to [`AnyVideoEncoder::encode`].
pub enum EncoderInput<'a> {
	VulkanImage(vk::Image),
	CudaZeroCopy {
		cuda_buffer: &'a crate::cuda::CudaVulkanBuffer,
		hdr_metadata: Option<crate::nvenc::HdrStaticMetadata>,
	},
}

/// A single encoded packet, backend-agnostic.
pub struct EncodedPacket {
	pub data: Vec<u8>,
	pub is_key_frame: bool,
	pub pts: u64,
}

/// Error from an encode attempt, distinguishing unrecoverable device loss (Vulkan only; the
/// whole encoding loop must exit) from a recoverable per-frame failure (log and skip).
pub enum EncodeError {
	Recoverable(String),
	DeviceLost(String),
}

impl std::fmt::Display for EncodeError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			EncodeError::Recoverable(e) | EncodeError::DeviceLost(e) => write!(f, "{e}"),
		}
	}
}

/// The active video encoder backend for a session.
pub enum AnyVideoEncoder {
	Vulkan(Box<VulkanEncoder>),
	Nvenc(NvencEncoderAdapter),
}

impl AnyVideoEncoder {
	pub fn input_kind(&self) -> EncoderInputKind {
		match self {
			Self::Vulkan(_) => EncoderInputKind::VulkanImage,
			Self::Nvenc(_) => EncoderInputKind::CudaZeroCopy,
		}
	}

	/// The image the converter should write into. Only meaningful for the Vulkan backend.
	pub fn vulkan_input_image(&self) -> Option<vk::Image> {
		match self {
			Self::Vulkan(e) => Some(e.input_image()),
			Self::Nvenc(_) => None,
		}
	}

	pub fn request_idr(&mut self) {
		match self {
			Self::Vulkan(e) => e.request_idr(),
			Self::Nvenc(e) => e.request_idr(),
		}
	}

	pub fn set_color_description(&mut self, desc: ColorDesc) -> Result<(), String> {
		match self {
			Self::Vulkan(e) => e.set_color_description(desc),
			Self::Nvenc(e) => e.set_color_description(desc),
		}
	}

	pub fn encode(&mut self, input: EncoderInput) -> Result<Vec<EncodedPacket>, EncodeError> {
		match (self, input) {
			(Self::Vulkan(e), EncoderInput::VulkanImage(image)) => e.encode(image),
			(
				Self::Nvenc(e),
				EncoderInput::CudaZeroCopy {
					cuda_buffer,
					hdr_metadata,
				},
			) => e.encode_zero_copy(cuda_buffer, hdr_metadata),
			_ => Err(EncodeError::Recoverable(
				"encoder input kind mismatch (internal pipeline bug)".to_string(),
			)),
		}
	}

	pub fn flush(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
		match self {
			Self::Vulkan(e) => e.flush(),
			Self::Nvenc(e) => e.flush(),
		}
	}
}
