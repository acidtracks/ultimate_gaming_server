//! Live-hardware verification for `moonshine_encoders::cuda`'s DMA-BUF import.
//!
//! Requires a real NVIDIA render node (`/dev/dri/renderD128` on this
//! deployment) and a working Vulkan + GBM driver stack; not runnable in CI.
//! Run explicitly with:
//! `cargo test -p moonshine-encoders --test cuda_dmabuf_import -- --ignored`
//!
//! Allocates a real GBM DMA-BUF, writes a known byte pattern into it via
//! Vulkan (`vkCmdClearColorImage` through the same `DmaBufImporter` the
//! production Vulkan encoder path uses — proven to work against this
//! GPU/driver by the live streaming already validated this session), then
//! imports the *same* DMA-BUF fd through `CudaImporter` and reads it back
//! with `cuMemcpyDtoH`, asserting the bytes match. This is the plan's Phase
//! 1 checkpoint: confirms `CudaImporter`'s fd/offset/stride/modifier
//! handling against the Vulkan importer's view of the same buffer, before
//! any color-conversion math is involved.
//!
//! (A CPU-mmap ground-truth write was tried first and dropped: NVIDIA's
//! proprietary GBM backend on this system returns `EACCES` from both
//! `gbm_bo_map` and `gbm_bo_write` regardless of usage flags — a driver
//! limitation, not something under this crate's control. Writing through
//! Vulkan instead exercises a path this session already proved works on
//! this exact GPU.)

use ash::vk;
use drm_fourcc::DrmFourcc;
use moonshine_encoders::cuda::{ffi, CudaContext, CudaImporter};
use moonshine_encoders::dmabuf::{DmaBufImporter, DmaBufPlane};
use moonshine_encoders::frame::{ExportedFrame, ExportedPlane};
use pixelforge::VideoContextBuilder;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

const RENDER_NODE: &str = "/dev/dri/renderD128";

/// B8G8R8A8_UNORM byte order is B, G, R, A. Using only 0.0/1.0 clear
/// components avoids float->UNORM rounding ambiguity (0.5 could round to
/// either 127 or 128 depending on the driver) — these two map exactly to
/// 0x00/0xFF, so the expected bytes are unambiguous.
const CLEAR_COLOR: vk::ClearColorValue = vk::ClearColorValue {
	float32: [1.0, 0.0, 1.0, 0.0], // R=1.0, G=0.0, B=1.0, A=0.0
};
const EXPECTED_PIXEL_BGRA: [u8; 4] = [0xFF, 0x00, 0xFF, 0x00]; // B, G, R, A

#[test]
#[ignore = "needs a live NVIDIA render node + Vulkan + GBM; not runnable in CI"]
fn cuda_import_matches_vulkan_written_bytes() {
	let Ok(context) = VideoContextBuilder::new()
		.app_name("moonshine-encoders cuda import test")
		.enable_validation(false)
		.build()
	else {
		eprintln!("Skipping cuda_import_matches_vulkan_written_bytes: Vulkan not available");
		return;
	};

	let card = File::open(RENDER_NODE).unwrap_or_else(|e| panic!("open {RENDER_NODE}: {e}"));
	let gbm_device = gbm::Device::new(card).expect("gbm::Device::new");

	let width = 64u32;
	let height = 64u32;
	let bo = gbm_device
		.create_buffer_object_with_modifiers::<()>(
			width,
			height,
			DrmFourcc::Xrgb8888,
			std::iter::once(drm_fourcc::DrmModifier::Linear),
		)
		.expect("create_buffer_object_with_modifiers");

	let stride = bo.stride();
	let offset = bo.offset(0);
	let modifier: u64 = bo.modifier().into();
	// Kept open for the whole test: both importers below dup() it rather
	// than consuming it, and the underlying DMA-BUF must stay alive for
	// both the Vulkan write and the CUDA readback.
	let dmabuf_fd = bo.fd().expect("bo.fd()");

	write_known_pattern_via_vulkan(&context, dmabuf_fd.as_raw_fd(), width, height, stride, offset, modifier);

	let frame = ExportedFrame {
		planes: vec![ExportedPlane {
			fd: dmabuf_fd.as_raw_fd(),
			offset,
			stride,
		}],
		format: DrmFourcc::Xrgb8888 as u32,
		modifier,
		width,
		height,
		created_at: Instant::now(),
		buffer_index: 0,
		consumed: Arc::new(AtomicBool::new(false)),
		color_space: Default::default(),
		hdr_metadata: None,
	};

	let cuda_context = Rc::new(CudaContext::new(0).expect("CudaContext::new"));
	{
		let mut supported: std::os::raw::c_int = -1;
		let rc = unsafe {
			ffi::cuDeviceGetAttribute(
				&mut supported,
				ffi::CUdevice_attribute::CU_DEVICE_ATTRIBUTE_DMA_BUF_SUPPORTED,
				0,
			)
		};
		ffi::check(rc).expect("cuDeviceGetAttribute");
		eprintln!("CU_DEVICE_ATTRIBUTE_DMA_BUF_SUPPORTED = {supported}");
	}
	let mut importer = CudaImporter::new(cuda_context.clone());
	let buffer = importer.import_or_reuse(&frame).expect("CudaImporter::import_or_reuse");

	let mut readback = vec![0u8; (stride * height) as usize];
	{
		let _guard = cuda_context.make_current().expect("make_current");
		let plane_ptr = buffer.plane_ptr(offset);
		let result = unsafe { ffi::cuMemcpyDtoH_v2(readback.as_mut_ptr() as *mut _, plane_ptr, readback.len()) };
		ffi::check(result).expect("cuMemcpyDtoH");
	}

	// Only the first `width * 4` bytes of each `stride`-sized row were
	// actually written by the clear; any stride padding is untouched GBM
	// allocation content and isn't part of what this test verifies.
	for row in 0..height {
		let row_start = (row * stride) as usize;
		for x in 0..width {
			let px = row_start + (x * 4) as usize;
			assert_eq!(
				&readback[px..px + 4],
				&EXPECTED_PIXEL_BGRA,
				"pixel ({x}, {row}) mismatch: CUDA-imported bytes did not match what Vulkan wrote"
			);
		}
	}
}

/// Import `fd` as a Vulkan image via the same `DmaBufImporter` the
/// production Vulkan encoder path uses, then clear it to [`CLEAR_COLOR`]
/// and wait for the GPU to finish — the same driver machinery already
/// proven to work on this GPU by this session's live streaming validation.
fn write_known_pattern_via_vulkan(
	context: &pixelforge::VideoContext,
	fd: std::os::fd::RawFd,
	width: u32,
	height: u32,
	stride: u32,
	offset: u32,
	modifier: u64,
) {
	let mut vk_importer = DmaBufImporter::new(context.clone()).expect("DmaBufImporter::new");
	let (image, _needs_transition) = vk_importer
		.import_or_reuse(
			fd,
			width,
			height,
			vk::Format::B8G8R8A8_UNORM,
			&[DmaBufPlane {
				fd,
				offset,
				stride,
				modifier,
			}],
		)
		.expect("DmaBufImporter::import_or_reuse");

	let device = context.device();
	let pool_info = vk::CommandPoolCreateInfo::default()
		.queue_family_index(context.compute_queue_family())
		.flags(vk::CommandPoolCreateFlags::TRANSIENT);
	let command_pool = unsafe { device.create_command_pool(&pool_info, None) }.expect("create_command_pool");

	let alloc_info = vk::CommandBufferAllocateInfo::default()
		.command_pool(command_pool)
		.level(vk::CommandBufferLevel::PRIMARY)
		.command_buffer_count(1);
	let command_buffer = unsafe { device.allocate_command_buffers(&alloc_info) }.expect("allocate_command_buffers")[0];

	let range = vk::ImageSubresourceRange {
		aspect_mask: vk::ImageAspectFlags::COLOR,
		base_mip_level: 0,
		level_count: 1,
		base_array_layer: 0,
		layer_count: 1,
	};

	unsafe {
		let begin_info = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
		device
			.begin_command_buffer(command_buffer, &begin_info)
			.expect("begin_command_buffer");

		let to_transfer_dst = vk::ImageMemoryBarrier::default()
			.old_layout(vk::ImageLayout::UNDEFINED)
			.new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
			.src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
			.dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
			.image(image)
			.subresource_range(range)
			.src_access_mask(vk::AccessFlags::empty())
			.dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
		device.cmd_pipeline_barrier(
			command_buffer,
			vk::PipelineStageFlags::TOP_OF_PIPE,
			vk::PipelineStageFlags::TRANSFER,
			vk::DependencyFlags::empty(),
			&[],
			&[],
			&[to_transfer_dst],
		);

		device.cmd_clear_color_image(
			command_buffer,
			image,
			vk::ImageLayout::TRANSFER_DST_OPTIMAL,
			&CLEAR_COLOR,
			&[range],
		);

		device.end_command_buffer(command_buffer).expect("end_command_buffer");

		let fence = device
			.create_fence(&vk::FenceCreateInfo::default(), None)
			.expect("create_fence");
		let command_buffers = [command_buffer];
		let submit_info = vk::SubmitInfo::default().command_buffers(&command_buffers);
		device
			.queue_submit(context.compute_queue(), &[submit_info], fence)
			.expect("queue_submit");
		device
			.wait_for_fences(&[fence], true, u64::MAX)
			.expect("wait_for_fences");
		device.destroy_fence(fence, None);
		device.destroy_command_pool(command_pool, None);
	}
}
