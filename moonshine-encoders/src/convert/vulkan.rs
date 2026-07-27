//! Vulkan compute-shader color converter (pixelforge).

use ash::vk;
use pixelforge::{ColorConverter, ColorConverterConfig, ColorSpace, InputFormat, PixelForgeError, VideoContext};

use super::super::import::ImportedFrame;
use super::ConvertError;
use crate::is_device_lost;

fn to_convert_error(e: PixelForgeError) -> ConvertError {
	let msg = format!("{e}");
	if is_device_lost(&e) {
		ConvertError::DeviceLost(msg)
	} else {
		ConvertError::Recoverable(msg)
	}
}

/// Vulkan compute-shader color converter — thin adapter over [`ColorConverter`].
pub struct VulkanFrameConverter {
	converter: ColorConverter,
}

impl VulkanFrameConverter {
	pub fn new(context: VideoContext, config: ColorConverterConfig) -> Result<Self, String> {
		Ok(Self {
			converter: ColorConverter::new(context, config)
				.map_err(|e| format!("Failed to create color converter: {e}"))?,
		})
	}

	pub fn input_format(&self) -> InputFormat {
		self.converter.config().input_format
	}

	pub fn set_color_space(&mut self, cs: ColorSpace) {
		self.converter.set_color_space(cs);
	}

	pub fn set_full_range(&mut self, full_range: bool) {
		self.converter.set_full_range(full_range);
	}

	pub fn set_sdr_reference_white_nits(&mut self, nits: f32) {
		self.converter.set_sdr_reference_white_nits(nits);
	}

	pub fn convert_to_image(&mut self, src: &ImportedFrame, target: vk::Image) -> Result<(), ConvertError> {
		self.converter
			.convert(src.image, src.layout, target)
			.map_err(to_convert_error)
	}

	pub fn convert_to_buffer(&mut self, src: &ImportedFrame) -> Result<&[u8], ConvertError> {
		self.converter
			.convert_to_buffer(src.image, src.layout)
			.map_err(to_convert_error)
	}

	/// Like `convert_to_buffer`, but leaves the result device-resident (see
	/// `pixelforge::ColorConverter::convert_to_device`) for a caller reading
	/// it back via `export_output_buffer_opaque_fd`'s CUDA import instead of
	/// a host-visible slice.
	pub fn convert_to_device(&mut self, src: &ImportedFrame) -> Result<(), ConvertError> {
		self.converter
			.convert_to_device(src.image, src.layout)
			.map_err(to_convert_error)
	}

	/// Export the output buffer's memory as an `OPAQUE_FD` handle for
	/// zero-copy CUDA import. Call once and cache the result — the buffer
	/// is allocated once at converter construction and reused every frame.
	pub fn export_output_buffer_opaque_fd(&self) -> Result<(std::os::fd::RawFd, u64), String> {
		self.converter
			.export_output_buffer_opaque_fd()
			.map_err(|e| format!("Failed to export output buffer: {e}"))
	}
}
