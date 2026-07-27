//! Vulkan compute pipeline creation for color conversion.
//!
//! This module handles the creation of the color converter's Vulkan resources,
//! including the compute pipeline built from the precompiled SPIR-V shader.

use super::{ColorConverter, ColorConverterConfig};
use crate::encoder::resources::find_memory_type;
use crate::error::{PixelForgeError, Result};
use crate::vulkan::VideoContext;
use ash::vk;
use ash::vk::TaggedStructure;

/// Precompiled SPIR-V bytecode for the color conversion compute shader.
const COLOR_CONVERT_SPIRV_BYTES: &[u8] = include_bytes!("../../shader/color_convert.spv");

/// Get the SPIR-V bytecode for the color conversion shader.
///
/// The shader expects:
/// - Push constants: width, height, input_format, output_format, color_space, full_range (6 × u32)
/// - Binding 0: Input image (sampler2D)
/// - Binding 1: Output buffer (YUV data)
///
/// Workgroup size: 8x8x1.
pub fn get_spirv_code() -> Result<Vec<u32>> {
	let words = COLOR_CONVERT_SPIRV_BYTES
		.chunks_exact(4)
		.map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
		.collect();
	Ok(words)
}

/// Create a color converter with all Vulkan resources.
pub fn create_converter(context: VideoContext, config: ColorConverterConfig) -> Result<ColorConverter> {
	if !context.has_descriptor_buffer() {
		return Err(PixelForgeError::NoSuitableDevice(
			"VK_EXT_descriptor_buffer with capture-replay is required but not available on this device".to_string(),
		));
	}

	let device = context.device();
	let instance = context.instance();
	let physical_device = context.physical_device();

	// Create descriptor set layout.
	let bindings = [
		// Binding 0: Source image sampler (replaces the old input buffer).
		vk::DescriptorSetLayoutBinding::default()
			.binding(0)
			.descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
			.descriptor_count(1)
			.stage_flags(vk::ShaderStageFlags::COMPUTE),
		// Binding 1: Output buffer (YUV)
		vk::DescriptorSetLayoutBinding::default()
			.binding(1)
			.descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
			.descriptor_count(1)
			.stage_flags(vk::ShaderStageFlags::COMPUTE),
	];

	let layout_info = vk::DescriptorSetLayoutCreateInfo::default()
		.flags(vk::DescriptorSetLayoutCreateFlags::DESCRIPTOR_BUFFER_EXT)
		.bindings(&bindings);

	let descriptor_set_layout = unsafe { device.create_descriptor_set_layout(&layout_info, None) }
		.map_err(|e| PixelForgeError::ResourceCreation(e.to_string()))?;

	// Create pipeline layout with push constants.
	let push_constant_range = vk::PushConstantRange::default()
		.stage_flags(vk::ShaderStageFlags::COMPUTE)
		.offset(0)
		.size(28); // 7 x u32: width, height, input_format, output_format, color_space, full_range, sdr_white_nits(f32)

	let pipeline_layout_info = vk::PipelineLayoutCreateInfo::default()
		.set_layouts(std::slice::from_ref(&descriptor_set_layout))
		.push_constant_ranges(std::slice::from_ref(&push_constant_range));

	let pipeline_layout = unsafe { device.create_pipeline_layout(&pipeline_layout_info, None) }
		.map_err(|e| PixelForgeError::ResourceCreation(e.to_string()))?;

	// Create compute shader module.
	let shader_code = get_spirv_code()?;
	let shader_info = vk::ShaderModuleCreateInfo::default().code(&shader_code);

	let shader_module = unsafe { device.create_shader_module(&shader_info, None) }
		.map_err(|e| PixelForgeError::ResourceCreation(e.to_string()))?;

	// Create compute pipeline.
	let entry_point = std::ffi::CString::new("main").unwrap();
	let stage_info = vk::PipelineShaderStageCreateInfo::default()
		.stage(vk::ShaderStageFlags::COMPUTE)
		.module(shader_module)
		.name(&entry_point);

	let pipeline_info = vk::ComputePipelineCreateInfo::default()
		.stage(stage_info)
		.layout(pipeline_layout);

	let pipeline = unsafe { device.create_compute_pipelines(vk::PipelineCache::null(), &[pipeline_info], None) }
		.map_err(|(_, e)| PixelForgeError::ResourceCreation(e.to_string()))?[0];

	// Destroy shader module (no longer needed after pipeline creation)
	unsafe { device.destroy_shader_module(shader_module, None) };

	// Calculate output buffer size.
	let output_size = config.output_format.output_size(config.width, config.height);

	// Create a nearest-neighbor sampler for texelFetch (the sampler state doesn't
	// matter for texelFetch, but Vulkan requires a valid one for combined image sampler).
	let sampler_info = vk::SamplerCreateInfo::default()
		.mag_filter(vk::Filter::NEAREST)
		.min_filter(vk::Filter::NEAREST)
		.address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
		.address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
		.address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE);

	let sampler = unsafe { device.create_sampler(&sampler_info, None) }
		.map_err(|e| PixelForgeError::ResourceCreation(format!("sampler creation: {}", e)))?;

	// Create output buffer (device local for compute shader output, transfer
	// source for image copy). Needs SHADER_DEVICE_ADDRESS so we can query a
	// device address to feed `VkDescriptorAddressInfoEXT` when populating
	// the storage-buffer descriptor at runtime.
	//
	// Also made exportable as an `OPAQUE_FD` external memory handle: this is
	// the buffer a caller can hand zero-copy to another API on the same
	// device (e.g. CUDA/NVENC via `cuImportExternalMemory`, see
	// `ColorConverter::export_output_buffer_opaque_fd`) instead of reading
	// it back through the host. The buffer/memory are created once here and
	// reused for the converter's whole lifetime, so this costs nothing for
	// callers that never export it.
	let (output_buffer, output_memory) = create_exportable_buffer(
		device,
		context.memory_properties(),
		output_size as vk::DeviceSize,
		vk::BufferUsageFlags::STORAGE_BUFFER
			| vk::BufferUsageFlags::TRANSFER_SRC
			| vk::BufferUsageFlags::TRANSFER_DST
			| vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS,
		vk::MemoryPropertyFlags::DEVICE_LOCAL,
		vk::MemoryPropertyFlags::empty(),
	)?;

	// Resolve the output buffer's device address. This goes into the
	// `VkDescriptorAddressInfoEXT` we pass to `vkGetDescriptorEXT` when
	// populating the storage-buffer descriptor each frame.
	let output_buffer_address =
		unsafe { device.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(output_buffer)) };

	// Host-visible readback buffer for `convert_to_buffer()` — same size as
	// `output_buffer`, populated via a device-side buffer-to-buffer copy.
	//
	// Prefer HOST_CACHED: HOST_VISIBLE|HOST_COHERENT-only memory is conventionally backed
	// by a write-combined CPU mapping (great for CPU *writes*, i.e. upload buffers —
	// pathologically slow for CPU/DMA *reads*, which is exactly what this buffer is for).
	// Without HOST_CACHED, `av_hwframe_transfer_data`'s host→device copy in the NVENC
	// backend was taking ~21ms per ~3MB frame instead of well under 1ms. Falls back to
	// non-cached if the driver doesn't expose a cached host-visible type at all.
	let avoid_device_local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
	let cached_properties = vk::MemoryPropertyFlags::HOST_VISIBLE
		| vk::MemoryPropertyFlags::HOST_COHERENT
		| vk::MemoryPropertyFlags::HOST_CACHED;
	let (readback_buffer, readback_memory) = create_buffer(
		device,
		context.memory_properties(),
		output_size as vk::DeviceSize,
		vk::BufferUsageFlags::TRANSFER_DST,
		cached_properties,
		avoid_device_local,
	)
	.or_else(|_| {
		create_buffer(
			device,
			context.memory_properties(),
			output_size as vk::DeviceSize,
			vk::BufferUsageFlags::TRANSFER_DST,
			vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
			avoid_device_local,
		)
	})?;
	let readback_ptr = unsafe {
		device
			.map_memory(readback_memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
			.map_err(|e| PixelForgeError::ResourceCreation(format!("map readback buffer: {}", e)))?
	} as *mut u8;

	// Query descriptor buffer properties to determine correct descriptor sizes.
	// The bug in the previous implementation was using the *capture-replay*
	// sizes (e.g. `sampler_capture_replay_descriptor_data_size`) — those are
	// for capture/replay tooling like RenderDoc and have nothing to do with
	// runtime descriptor population. The correct sizes for in-buffer
	// descriptors are the regular `*_descriptor_size` fields.
	let mut db_props = vk::PhysicalDeviceDescriptorBufferPropertiesEXT::default();
	let mut props = vk::PhysicalDeviceProperties2::default().push(&mut db_props);
	unsafe {
		instance.get_physical_device_properties2(physical_device, &mut props);
	}
	let combined_image_sampler_size = db_props.combined_image_sampler_descriptor_size;
	let storage_buffer_size_descriptor = db_props.storage_buffer_descriptor_size;

	// Query descriptor set layout size and binding offsets for correct buffer sizing.
	let ext_device = ash::ext::descriptor_buffer::Device::load(context.instance(), context.device());
	let vk_device = context.device().handle();
	let mut layout_size = 0u64;
	unsafe {
		(ext_device.fp().get_descriptor_set_layout_size_ext)(vk_device, descriptor_set_layout, &mut layout_size);
	}
	let binding0_offset = unsafe {
		let mut offset = 0u64;
		(ext_device.fp().get_descriptor_set_layout_binding_offset_ext)(
			vk_device,
			descriptor_set_layout,
			0,
			&mut offset,
		);
		offset
	};
	let binding1_offset = unsafe {
		let mut offset = 0u64;
		(ext_device.fp().get_descriptor_set_layout_binding_offset_ext)(
			vk_device,
			descriptor_set_layout,
			1,
			&mut offset,
		);
		offset
	};

	// Descriptor buffer layout:
	//   Offset 0:    Sampler + image view capture payload (binding 0)
	//   Offset X:    Buffer capture payload (binding 1)
	// The total size is the layout size which accounts for alignment.
	let descriptor_buffer_size: vk::DeviceSize = layout_size as vk::DeviceSize;

	let (descriptor_buffer, descriptor_buffer_memory) = crate::encoder::resources::create_buffer_with_device_address(
		device,
		context.memory_properties(),
		descriptor_buffer_size,
		vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS | vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT,
		vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
	)?;

	// Get the buffer's device address for binding descriptor buffers.
	// cmdBindDescriptorBuffers requires the buffer's device address, not the memory capture address.
	let buf_addr_info = vk::BufferDeviceAddressInfo::default().buffer(descriptor_buffer);
	let descriptor_buffer_address = unsafe { device.get_buffer_device_address(&buf_addr_info) };

	// Persistent map the descriptor buffer (HOST_COHERENT, no flush needed).
	let descriptor_buffer_ptr = unsafe {
		device
			.map_memory(descriptor_buffer_memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
			.map_err(|e| PixelForgeError::ResourceCreation(format!("map descriptor buffer: {}", e)))?
	};
	let descriptor_buffer_ptr = descriptor_buffer_ptr as *mut u8;

	// Create command pool for compute queue.
	let pool_info = vk::CommandPoolCreateInfo::default()
		.queue_family_index(context.compute_queue_family())
		.flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);

	let command_pool = unsafe { device.create_command_pool(&pool_info, None) }
		.map_err(|e| PixelForgeError::CommandBuffer(e.to_string()))?;

	// Allocate command buffer.
	let alloc_info = vk::CommandBufferAllocateInfo::default()
		.command_pool(command_pool)
		.level(vk::CommandBufferLevel::PRIMARY)
		.command_buffer_count(1);

	let command_buffer = unsafe { device.allocate_command_buffers(&alloc_info) }
		.map_err(|e| PixelForgeError::CommandBuffer(e.to_string()))?[0];

	// Create fence for synchronization.
	let fence_info = vk::FenceCreateInfo::default();
	let fence =
		unsafe { device.create_fence(&fence_info, None) }.map_err(|e| PixelForgeError::CommandBuffer(e.to_string()))?;

	Ok(ColorConverter {
		context,
		config,
		descriptor_set_layout,
		pipeline_layout,
		pipeline,
		sampler,
		cached_src_view: None,
		output_buffer,
		output_memory,
		output_buffer_size: output_size,
		output_buffer_address,
		readback_buffer,
		readback_memory,
		readback_ptr,
		command_pool,
		command_buffer,
		fence,
		// Descriptor buffer fields.
		descriptor_buffer,
		descriptor_buffer_memory,
		descriptor_buffer_address,
		descriptor_buffer_usage: vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS
			| vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT,
		descriptor_buffer_ptr,
		combined_image_sampler_descriptor_size: combined_image_sampler_size,
		storage_buffer_descriptor_size: storage_buffer_size_descriptor,
		ext_device,
		// Layout info for correct offset computation.
		binding0_offset,
		binding1_offset,
	})
}

/// Create a buffer with associated memory.
///
/// `avoid` excludes memory types carrying any of these flags, preferred over a plain
/// superset match of `properties` — e.g. requesting `HOST_VISIBLE` while avoiding
/// `DEVICE_LOCAL` steers away from a combined DEVICE_LOCAL+HOST_VISIBLE heap (such as an
/// NVIDIA ReBAR-mapped VRAM heap) toward plain system RAM. CPU *reads* from a ReBAR/BAR
/// window are dramatically slower than from system RAM (the window is typically
/// write-combined, which is fine for CPU writes but pathological for CPU/DMA-engine reads —
/// this showed up as `av_hwframe_transfer_data`'s host→device copy in the NVENC backend
/// taking ~21ms instead of well under 1ms for a ~3MB frame, because it was reading the
/// "host-visible" readback buffer from VRAM over PCIe instead of from RAM). Falls back to
/// a plain superset match if no type avoiding `avoid` exists.
fn create_buffer(
	device: &ash::Device,
	memory_properties: &vk::PhysicalDeviceMemoryProperties,
	size: vk::DeviceSize,
	usage: vk::BufferUsageFlags,
	properties: vk::MemoryPropertyFlags,
	avoid: vk::MemoryPropertyFlags,
) -> Result<(vk::Buffer, vk::DeviceMemory)> {
	let buffer_info = vk::BufferCreateInfo::default()
		.size(size)
		.usage(usage)
		.sharing_mode(vk::SharingMode::EXCLUSIVE);

	let buffer = unsafe { device.create_buffer(&buffer_info, None) }
		.map_err(|e| PixelForgeError::ResourceCreation(format!("buffer creation: {}", e)))?;

	let mem_requirements = unsafe { device.get_buffer_memory_requirements(buffer) };

	let memory_type_index = (0..memory_properties.memory_type_count)
		.find(|&i| {
			(mem_requirements.memory_type_bits & (1 << i)) != 0
				&& memory_properties.memory_types[i as usize]
					.property_flags
					.contains(properties)
				&& !memory_properties.memory_types[i as usize]
					.property_flags
					.intersects(avoid)
		})
		.or_else(|| find_memory_type(memory_properties, mem_requirements.memory_type_bits, properties))
		.ok_or_else(|| {
			PixelForgeError::MemoryAllocation(format!(
				"No suitable memory type for buffer with properties {:?}",
				properties
			))
		})?;

	let alloc_info = vk::MemoryAllocateInfo::default()
		.allocation_size(mem_requirements.size)
		.memory_type_index(memory_type_index);

	let memory = unsafe { device.allocate_memory(&alloc_info, None) }
		.map_err(|e| PixelForgeError::MemoryAllocation(e.to_string()))?;

	unsafe { device.bind_buffer_memory(buffer, memory, 0) }
		.map_err(|e| PixelForgeError::MemoryAllocation(e.to_string()))?;

	Ok((buffer, memory))
}

/// Like `create_buffer`, but the buffer and its memory are created with the
/// `VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD` handle type declared up front
/// (`VkExternalMemoryBufferCreateInfo` / `VkExportMemoryAllocateInfo`), so
/// the memory can later be exported via `vkGetMemoryFdKHR` and imported
/// zero-copy into another API on the same device (verified against CUDA's
/// `cuImportExternalMemory`). Vulkan requires these declared at creation
/// time — memory not allocated this way can never be exported later.
fn create_exportable_buffer(
	device: &ash::Device,
	memory_properties: &vk::PhysicalDeviceMemoryProperties,
	size: vk::DeviceSize,
	usage: vk::BufferUsageFlags,
	properties: vk::MemoryPropertyFlags,
	avoid: vk::MemoryPropertyFlags,
) -> Result<(vk::Buffer, vk::DeviceMemory)> {
	let mut external_buffer_info =
		vk::ExternalMemoryBufferCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
	let mut buffer_info = vk::BufferCreateInfo::default()
		.size(size)
		.usage(usage)
		.sharing_mode(vk::SharingMode::EXCLUSIVE);
	buffer_info.p_next = &mut external_buffer_info as *mut vk::ExternalMemoryBufferCreateInfo as *mut _;

	let buffer = unsafe { device.create_buffer(&buffer_info, None) }
		.map_err(|e| PixelForgeError::ResourceCreation(format!("exportable buffer creation: {}", e)))?;

	let mem_requirements = unsafe { device.get_buffer_memory_requirements(buffer) };

	let memory_type_index = (0..memory_properties.memory_type_count)
		.find(|&i| {
			(mem_requirements.memory_type_bits & (1 << i)) != 0
				&& memory_properties.memory_types[i as usize]
					.property_flags
					.contains(properties)
				&& !memory_properties.memory_types[i as usize]
					.property_flags
					.intersects(avoid)
		})
		.or_else(|| find_memory_type(memory_properties, mem_requirements.memory_type_bits, properties))
		.ok_or_else(|| {
			PixelForgeError::MemoryAllocation(format!(
				"No suitable memory type for exportable buffer with properties {:?}",
				properties
			))
		})?;

	let mut export_info =
		vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
	let mut alloc_info = vk::MemoryAllocateInfo::default()
		.allocation_size(mem_requirements.size)
		.memory_type_index(memory_type_index);
	alloc_info.p_next = &mut export_info as *mut vk::ExportMemoryAllocateInfo as *mut _;

	let memory = unsafe { device.allocate_memory(&alloc_info, None) }
		.map_err(|e| PixelForgeError::MemoryAllocation(e.to_string()))?;

	unsafe { device.bind_buffer_memory(buffer, memory, 0) }
		.map_err(|e| PixelForgeError::MemoryAllocation(e.to_string()))?;

	Ok((buffer, memory))
}
