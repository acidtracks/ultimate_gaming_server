//! Vulkan/DMA-BUF frame importer.

use ash::vk;
use pixelforge::{InputFormat, VideoContext};

use crate::frame::ExportedFrame;

use super::ImportedFrame;
use crate::dmabuf::{DmaBufImporter, DmaBufPlane};

/// Map a DRM fourcc format code to the corresponding pixelforge InputFormat
/// and Vulkan import format.
pub fn drm_fourcc_to_input(fourcc: u32) -> (InputFormat, vk::Format) {
	// DRM fourcc values (from drm_fourcc.h):
	// ARGB8888 = 0x34325241, XRGB8888 = 0x34325258
	// ABGR8888 = 0x34324241, XBGR8888 = 0x34324258
	// ABGR2101010 = 0x30334241, XBGR2101010 = 0x30334258
	// ARGB2101010 = 0x30335241, XRGB2101010 = 0x30335258
	// ABGR16161616F = 0x48344241, XBGR16161616F = 0x48344258
	//
	// X-variants share the same bit layout as their A-counterparts; the
	// alpha bits are simply ignored. vkd3d-proton's swapchain typically
	// allocates XBGR2101010 (XB30) for HDR — treating that as the BGRx
	// fallback (8-bit BGRA) produces rainbow corruption when 10-bit
	// packed data is read as 8-bit channels.
	match fourcc {
		0x34324241 | 0x34324258 => (InputFormat::RGBA, vk::Format::R8G8B8A8_UNORM), // ABGR/XBGR8888
		0x30334241 | 0x30334258 => {
			(InputFormat::ABGR2101010, vk::Format::A2B10G10R10_UNORM_PACK32) // ABGR/XBGR 2101010
		},
		0x48344241 | 0x48344258 => (InputFormat::RGBA16F, vk::Format::R16G16B16A16_SFLOAT), // ABGR/XBGR16161616F
		_ => (InputFormat::BGRx, vk::Format::B8G8R8A8_UNORM),                               // ARGB/XRGB8888 (fallback)
	}
}

/// Vulkan/DMA-BUF frame importer — thin adapter over [`DmaBufImporter`] implementing the
/// backend-agnostic import step of the pipeline.
pub struct VulkanFrameImporter {
	importer: DmaBufImporter,
}

impl VulkanFrameImporter {
	pub fn new(context: VideoContext) -> Result<Self, String> {
		Ok(Self {
			importer: DmaBufImporter::new(context)?,
		})
	}

	pub fn import_or_reuse(&mut self, frame: &ExportedFrame) -> Result<ImportedFrame, String> {
		let mut planes_buf = [DmaBufPlane {
			fd: 0,
			offset: 0,
			stride: 0,
			modifier: 0,
		}; 4];
		let plane_count = frame.planes.len().min(4);
		for (i, p) in frame.planes.iter().take(4).enumerate() {
			planes_buf[i] = DmaBufPlane {
				fd: p.fd,
				offset: p.offset,
				stride: p.stride,
				modifier: frame.modifier,
			};
		}
		let planes = &planes_buf[..plane_count];

		let (input_format, import_vk_format) = drm_fourcc_to_input(frame.format);

		let (image, needs_transition) =
			self.importer
				.import_or_reuse(planes[0].fd, frame.width, frame.height, import_vk_format, planes)?;

		// First-time imports are in UNDEFINED layout; the converter handles the
		// transition inside its command buffer. Cached imports were left in
		// GENERAL by the previous convert.
		let layout = if needs_transition {
			vk::ImageLayout::UNDEFINED
		} else {
			vk::ImageLayout::GENERAL
		};

		Ok(ImportedFrame {
			image,
			layout,
			input_format,
		})
	}
}

#[cfg(test)]
#[path = "../tests/import_vulkan.rs"]
mod tests;
