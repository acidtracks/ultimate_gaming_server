use super::{buffer_identity, DmaBufPlane, ImportParams};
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

#[test]
fn buffer_identity_distinguishes_buffers_on_a_recycled_fd_number() {
	// A swapchain recreated with identical parameters (e.g. SDR -> HDR10, which only changes the
	// color space) gets new buffers that often land on the fd numbers the old ones just freed.
	// The cache key must tell them apart even though fd number and import params are equal.
	use std::os::unix::io::AsRawFd;
	let dir = std::env::temp_dir();
	let first = std::fs::File::create(dir.join(format!("ugs-dmabuf-id-a-{}", std::process::id()))).unwrap();
	let first_fd = first.as_raw_fd();
	let first_id = buffer_identity(first_fd).unwrap();
	assert_eq!(buffer_identity(first_fd).unwrap(), first_id, "identity must be stable for one buffer");
	drop(first);

	let second = std::fs::File::create(dir.join(format!("ugs-dmabuf-id-b-{}", std::process::id()))).unwrap();
	// The kernel hands out the lowest free fd, so this normally reuses `first_fd`; a test running
	// in parallel may grab it first, in which case there is no recycled number to check against.
	if second.as_raw_fd() == first_fd {
		assert_ne!(buffer_identity(second.as_raw_fd()).unwrap(), first_id);
	}

	let _ = std::fs::remove_file(dir.join(format!("ugs-dmabuf-id-a-{}", std::process::id())));
	let _ = std::fs::remove_file(dir.join(format!("ugs-dmabuf-id-b-{}", std::process::id())));
}
