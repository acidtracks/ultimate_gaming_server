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
mod tests {
	use super::drm_fourcc_to_input;
	use ash::vk;
	use pixelforge::InputFormat;

	// DRM fourccs — kept in the test module to document the byte ordering
	// explicitly and guard against accidental typos in the production match.
	// Layout: fourcc_code(a, b, c, d) = a | b<<8 | c<<16 | d<<24.
	const ABGR8888: u32 = 0x34324241; // "AB24"
	const XBGR8888: u32 = 0x34324258; // "XB24"
	const ABGR2101010: u32 = 0x30334241; // "AB30"
	const XBGR2101010: u32 = 0x30334258; // "XB30"
	const ABGR16161616F: u32 = 0x48344241; // "AB4H"
	const XBGR16161616F: u32 = 0x48344258; // "XB4H"

	#[test]
	fn drm_fourcc_abgr_xbgr_8bit_maps_to_rgba() {
		// 8-bit ABGR/XBGR share the same bit layout (alpha vs. padding) and
		// map to R8G8B8A8_UNORM.
		for fourcc in [ABGR8888, XBGR8888] {
			let (fmt, vk) = drm_fourcc_to_input(fourcc);
			assert_eq!(fmt, InputFormat::RGBA);
			assert_eq!(vk, vk::Format::R8G8B8A8_UNORM);
		}
	}

	#[test]
	fn drm_fourcc_abgr_xbgr_10bit_maps_to_a2b10g10r10() {
		for fourcc in [ABGR2101010, XBGR2101010] {
			let (fmt, vk) = drm_fourcc_to_input(fourcc);
			assert_eq!(fmt, InputFormat::ABGR2101010);
			assert_eq!(vk, vk::Format::A2B10G10R10_UNORM_PACK32);
		}
	}

	#[test]
	fn drm_fourcc_abgr_xbgr_fp16_maps_to_rgba16f() {
		// Regression guard for the XBGR16161616F (XB4H) case: NVIDIA's Wayland
		// WSI emits the X-variant for FP16 scRGB swapchains, and handling only
		// the A-variant caused 16F buffers to fall through to the 8-bit BGRx
		// fallback and produce garbled pixels.
		for fourcc in [ABGR16161616F, XBGR16161616F] {
			let (fmt, vk) = drm_fourcc_to_input(fourcc);
			assert_eq!(fmt, InputFormat::RGBA16F);
			assert_eq!(vk, vk::Format::R16G16B16A16_SFLOAT);
		}
	}

	#[test]
	fn drm_fourcc_unknown_falls_back_to_bgrx() {
		// Anything outside the known set must fall back to the 8-bit BGRx
		// assumption — matches the `_ =>` arm in the production match.
		let (fmt, vk) = drm_fourcc_to_input(0xDEADBEEF);
		assert_eq!(fmt, InputFormat::BGRx);
		assert_eq!(vk, vk::Format::B8G8R8A8_UNORM);
	}
}
