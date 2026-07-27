//! Tests whether CUDA can import memory that Vulkan itself allocated and
//! exported via `VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT_KHR`, as
//! opposed to `cuda_dmabuf_import.rs`'s test of importing a foreign
//! (GBM/DRM-KMS-originated) DMA-BUF via `CU_EXTERNAL_MEMORY_HANDLE_TYPE_DMABUF_FD`
//! (which fails on this device: `CU_DEVICE_ATTRIBUTE_DMA_BUF_SUPPORTED == 0`).
//!
//! `OPAQUE_FD` is the older, same-vendor Vulkan<->CUDA interop mechanism
//! (the pattern used by NVIDIA's own `simpleVulkan` CUDA sample) and is a
//! logically distinct capability from generic Linux DMA-BUF import — this
//! test exists to find out empirically whether it's available here, since
//! it doesn't depend on the attribute that gated the other test out.
//!
//! Not runnable in CI (needs a live NVIDIA GPU + Vulkan). Run explicitly:
//! `cargo test -p moonshine-encoders --test cuda_vulkan_opaque_fd_interop -- --ignored --nocapture`

use ash::vk;
use moonshine_encoders::cuda::{ffi, CudaContext};
use pixelforge::VideoContextBuilder;

const BUFFER_SIZE: vk::DeviceSize = 64 * 1024;
const FILL_PATTERN: u32 = 0xDEAD_BEEF;

#[test]
#[ignore = "needs a live NVIDIA GPU + Vulkan; not runnable in CI"]
fn cuda_imports_vulkan_native_opaque_fd_memory() {
	let Ok(context) = VideoContextBuilder::new()
		.app_name("cuda-vulkan-opaque-fd-interop-test")
		.enable_validation(false)
		.build()
	else {
		eprintln!("Skipping: Vulkan not available");
		return;
	};

	let device = context.device();
	let external_memory_fd = ash::khr::external_memory_fd::Device::load(context.instance(), device);

	// --- Create a Vulkan-native buffer, exportable as an OPAQUE_FD handle ---

	let mut external_buffer_info =
		vk::ExternalMemoryBufferCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
	let mut buffer_info = vk::BufferCreateInfo::default()
		.size(BUFFER_SIZE)
		.usage(vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST)
		.sharing_mode(vk::SharingMode::EXCLUSIVE);
	buffer_info.p_next = &mut external_buffer_info as *mut _ as *mut _;
	let buffer = unsafe { device.create_buffer(&buffer_info, None) }.expect("create_buffer");

	let mem_requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
	let memory_type_index = context
		.find_memory_type(mem_requirements.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
		.expect("no suitable memory type");

	let mut export_info =
		vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
	let mut alloc_info = vk::MemoryAllocateInfo::default()
		.allocation_size(mem_requirements.size)
		.memory_type_index(memory_type_index);
	alloc_info.p_next = &mut export_info as *mut _ as *mut _;
	let memory = unsafe { device.allocate_memory(&alloc_info, None) }.expect("allocate_memory (exportable)");
	unsafe { device.bind_buffer_memory(buffer, memory, 0) }.expect("bind_buffer_memory");

	// --- Fill it with a known pattern via the GPU ---

	let pool_info = vk::CommandPoolCreateInfo::default()
		.queue_family_index(context.compute_queue_family())
		.flags(vk::CommandPoolCreateFlags::TRANSIENT);
	let command_pool = unsafe { device.create_command_pool(&pool_info, None) }.expect("create_command_pool");
	let alloc_info_cb = vk::CommandBufferAllocateInfo::default()
		.command_pool(command_pool)
		.level(vk::CommandBufferLevel::PRIMARY)
		.command_buffer_count(1);
	let command_buffer =
		unsafe { device.allocate_command_buffers(&alloc_info_cb) }.expect("allocate_command_buffers")[0];

	unsafe {
		let begin_info = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
		device
			.begin_command_buffer(command_buffer, &begin_info)
			.expect("begin_command_buffer");
		device.cmd_fill_buffer(command_buffer, buffer, 0, BUFFER_SIZE, FILL_PATTERN);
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
	}

	// --- Export as an OPAQUE_FD handle ---

	let get_fd_info = vk::MemoryGetFdInfoKHR::default()
		.memory(memory)
		.handle_type(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
	let fd = unsafe { external_memory_fd.get_memory_fd(&get_fd_info) }.expect("vkGetMemoryFdKHR");
	eprintln!("Exported Vulkan memory as OPAQUE_FD: fd={fd}");

	// --- Import into CUDA and read back ---

	let cuda_context = CudaContext::new(0).expect("CudaContext::new");
	let readback = {
		let _guard = cuda_context.make_current().expect("make_current");

		let handle_desc = ffi::CUDA_EXTERNAL_MEMORY_HANDLE_DESC {
			type_: ffi::CUexternalMemoryHandleType::CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD,
			handle: ffi::CUDA_EXTERNAL_MEMORY_HANDLE_DESC_st__bindgen_ty_1 { fd },
			size: BUFFER_SIZE,
			flags: 0,
			reserved: [0; 16],
		};

		let mut external_memory: ffi::CUexternalMemory = std::ptr::null_mut();
		let import_result = unsafe { ffi::cuImportExternalMemory(&mut external_memory, &handle_desc) };
		if let Err(e) = ffi::check(import_result) {
			unsafe { libc::close(fd) };
			panic!("cuImportExternalMemory (OPAQUE_FD) failed: {e}");
		}
		eprintln!("cuImportExternalMemory (OPAQUE_FD) succeeded");

		let buffer_desc = ffi::CUDA_EXTERNAL_MEMORY_BUFFER_DESC {
			offset: 0,
			size: BUFFER_SIZE,
			flags: 0,
			reserved: [0; 16],
		};
		let mut device_ptr: ffi::CUdeviceptr = 0;
		ffi::check(unsafe { ffi::cuExternalMemoryGetMappedBuffer(&mut device_ptr, external_memory, &buffer_desc) })
			.expect("cuExternalMemoryGetMappedBuffer");
		eprintln!("cuExternalMemoryGetMappedBuffer succeeded: devPtr={device_ptr:#x}");

		let mut readback = vec![0u8; BUFFER_SIZE as usize];
		ffi::check(unsafe { ffi::cuMemcpyDtoH_v2(readback.as_mut_ptr() as *mut _, device_ptr, readback.len()) })
			.expect("cuMemcpyDtoH");

		ffi::check(unsafe { ffi::cuMemFree_v2(device_ptr) }).expect("cuMemFree");
		ffi::check(unsafe { ffi::cuDestroyExternalMemory(external_memory) }).expect("cuDestroyExternalMemory");

		readback
	};

	unsafe {
		device.destroy_command_pool(command_pool, None);
		device.destroy_buffer(buffer, None);
		device.free_memory(memory, None);
	}

	let expected: Vec<u8> = FILL_PATTERN.to_le_bytes().repeat(BUFFER_SIZE as usize / 4);
	assert_eq!(
		readback, expected,
		"CUDA-imported bytes did not match the Vulkan fill pattern"
	);
	eprintln!("SUCCESS: CUDA read back exactly what Vulkan wrote via OPAQUE_FD interop.");
}
