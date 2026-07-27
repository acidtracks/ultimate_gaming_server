//! Color-conversion (RGB → YUV) backends.
//!
//! Only a Vulkan compute-shader converter (pixelforge) exists today; the
//! [`crate::VideoConvertBackend`] config knob and this module
//! boundary exist so a future backend can be added without touching the rest of the pipeline.

mod vulkan;

pub use vulkan::VulkanFrameConverter;

use ash::vk;
use pixelforge::{ColorConverterConfig, ColorSpace, InputFormat, VideoContext};

use crate::ResolvedVideoConvertBackend;

use super::import::ImportedFrame;

/// Error from a color-conversion attempt, distinguishing unrecoverable GPU device loss
/// (the whole encoding loop must exit) from a recoverable per-frame failure (log and skip).
pub enum ConvertError {
	Recoverable(String),
	DeviceLost(String),
}

impl std::fmt::Display for ConvertError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			ConvertError::Recoverable(e) | ConvertError::DeviceLost(e) => write!(f, "{e}"),
		}
	}
}

/// The active color-conversion backend for a session.
pub enum AnyFrameConverter {
	Vulkan(VulkanFrameConverter),
}

impl AnyFrameConverter {
	pub fn new(
		backend: ResolvedVideoConvertBackend,
		context: VideoContext,
		config: ColorConverterConfig,
	) -> Result<Self, String> {
		match backend {
			ResolvedVideoConvertBackend::Vulkan => Ok(Self::Vulkan(VulkanFrameConverter::new(context, config)?)),
		}
	}

	pub fn input_format(&self) -> InputFormat {
		match self {
			Self::Vulkan(c) => c.input_format(),
		}
	}

	pub fn set_color_space(&mut self, cs: ColorSpace) {
		match self {
			Self::Vulkan(c) => c.set_color_space(cs),
		}
	}

	pub fn set_full_range(&mut self, full_range: bool) {
		match self {
			Self::Vulkan(c) => c.set_full_range(full_range),
		}
	}

	pub fn set_sdr_reference_white_nits(&mut self, nits: f32) {
		match self {
			Self::Vulkan(c) => c.set_sdr_reference_white_nits(nits),
		}
	}

	/// Convert into a `vk::Image` (for the Vulkan Video Encode backend).
	pub fn convert_to_image(&mut self, src: &ImportedFrame, target: vk::Image) -> Result<(), ConvertError> {
		match self {
			Self::Vulkan(c) => c.convert_to_image(src, target),
		}
	}

	/// Convert into raw host YUV bytes (for the NVENC backend's host-copy path).
	pub fn convert_to_buffer(&mut self, src: &ImportedFrame) -> Result<&[u8], ConvertError> {
		match self {
			Self::Vulkan(c) => c.convert_to_buffer(src),
		}
	}

	/// Convert, leaving the result device-resident (for the NVENC backend's
	/// zero-copy path, see `export_output_buffer_opaque_fd`).
	pub fn convert_to_device(&mut self, src: &ImportedFrame) -> Result<(), ConvertError> {
		match self {
			Self::Vulkan(c) => c.convert_to_device(src),
		}
	}

	/// Export the converter's output buffer as an `OPAQUE_FD` handle for
	/// zero-copy CUDA import. Call once and cache the result.
	pub fn export_output_buffer_opaque_fd(&self) -> Result<(std::os::fd::RawFd, u64), String> {
		match self {
			Self::Vulkan(c) => c.export_output_buffer_opaque_fd(),
		}
	}
}
