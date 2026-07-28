use super::{DmaBufPlane, ImportParams};
use ash::vk;

fn plane(offset: u32, stride: u32) -> DmaBufPlane {
	DmaBufPlane {
		fd: 42,
		offset,
		stride,
		modifier: 0xdead,
	}
}

#[test]
fn import_params_match_for_identical_buffer() {
	let a = ImportParams::new(1920, 1080, vk::Format::A2B10G10R10_UNORM_PACK32, &[plane(0, 7680)]);
	let b = ImportParams::new(1920, 1080, vk::Format::A2B10G10R10_UNORM_PACK32, &[plane(0, 7680)]);
	assert_eq!(a, b);
}

#[test]
fn import_params_detect_recycled_fd_after_format_switch() {
	// PQ→scRGB swapchain recreation: the new FP16 buffer can land on the
	// same fd number as the destroyed 10-bit buffer, with a different
	// format and stride. The cache must not treat this as a hit.
	let pq = ImportParams::new(1920, 1080, vk::Format::A2B10G10R10_UNORM_PACK32, &[plane(0, 7680)]);
	let scrgb = ImportParams::new(1920, 1080, vk::Format::R16G16B16A16_SFLOAT, &[plane(0, 15360)]);
	assert_ne!(pq, scrgb);
}

#[test]
fn import_params_detect_stride_only_change() {
	let a = ImportParams::new(1920, 1080, vk::Format::R16G16B16A16_SFLOAT, &[plane(0, 15360)]);
	let b = ImportParams::new(1920, 1080, vk::Format::R16G16B16A16_SFLOAT, &[plane(0, 16384)]);
	assert_ne!(a, b);
}
