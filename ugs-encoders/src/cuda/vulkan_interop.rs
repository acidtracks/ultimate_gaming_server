//! Zero-copy interop between a Vulkan-allocated `OPAQUE_FD` buffer and CUDA.
//!
//! Distinct from `import.rs`'s `CudaImporter`: that module imports a
//! *foreign* (GBM/DRM-KMS) DMA-BUF per compositor frame, which this device's
//! driver cannot do (`CU_DEVICE_ATTRIBUTE_DMA_BUF_SUPPORTED == 0`, verified
//! empirically). This module instead imports memory Vulkan itself allocated
//! and exported via `VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT_KHR` — a
//! same-vendor interop path that works on this GPU/driver (also verified
//! empirically) and backs `pixelforge::ColorConverter`'s output buffer,
//! which is created once and reused for the pipeline's whole lifetime — so
//! this only needs to import once, not per frame, unlike `CudaImporter`.

use super::context::CudaContext;
use super::ffi::{self, check, CudaError};
use std::os::fd::RawFd;
use std::rc::Rc;

/// A Vulkan `OPAQUE_FD`-exported buffer imported into CUDA once and kept
/// resident for the life of the encoder pipeline.
pub struct CudaVulkanBuffer {
	context: Rc<CudaContext>,
	external_memory: ffi::CUexternalMemory,
	device_ptr: ffi::CUdeviceptr,
	size: u64,
}

impl CudaVulkanBuffer {
	/// Import a Vulkan `OPAQUE_FD` memory export (see
	/// `pixelforge::ColorConverter::export_output_buffer_opaque_fd`) into
	/// CUDA. Takes ownership of `fd` on success (CUDA becomes responsible
	/// for closing it); on failure this closes it itself.
	pub fn import(context: Rc<CudaContext>, fd: RawFd, size: u64) -> Result<Self, CudaError> {
		let _guard = context.make_current()?;

		// Built explicitly rather than `mem::zeroed()`: `type_`'s enum type
		// has no variant at discriminant 0 (see `CudaImporter::import_internal`
		// for the same reasoning).
		let handle_desc = ffi::CUDA_EXTERNAL_MEMORY_HANDLE_DESC {
			type_: ffi::CUexternalMemoryHandleType::CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD,
			handle: ffi::CUDA_EXTERNAL_MEMORY_HANDLE_DESC_st__bindgen_ty_1 { fd },
			size,
			flags: 0,
			reserved: [0; 16],
		};

		let mut external_memory: ffi::CUexternalMemory = std::ptr::null_mut();
		let result = unsafe { ffi::cuImportExternalMemory(&mut external_memory, &handle_desc) };
		if let Err(e) = check(result) {
			unsafe { libc::close(fd) };
			return Err(e);
		}

		let buffer_desc = ffi::CUDA_EXTERNAL_MEMORY_BUFFER_DESC {
			offset: 0,
			size,
			flags: 0,
			reserved: [0; 16],
		};
		let mut device_ptr: ffi::CUdeviceptr = 0;
		if let Err(e) =
			check(unsafe { ffi::cuExternalMemoryGetMappedBuffer(&mut device_ptr, external_memory, &buffer_desc) })
		{
			unsafe { ffi::cuDestroyExternalMemory(external_memory) };
			return Err(e);
		}
		drop(_guard);

		Ok(Self {
			context,
			external_memory,
			device_ptr,
			size,
		})
	}

	/// Copy a rectangular plane from this buffer into another device
	/// buffer, respecting differing row pitches on each side (GPU-to-GPU,
	/// no host involvement) — the zero-copy replacement for
	/// `av_hwframe_transfer_data`'s row-aware host upload, which handles
	/// exactly this kind of pitch mismatch (pixelforge's tightly-packed
	/// output vs. FFmpeg/NVENC's pitch-aligned CUDA allocation).
	#[allow(clippy::too_many_arguments)]
	pub fn copy_plane_2d(
		&self,
		src_offset: u64,
		src_pitch: usize,
		dst_ptr: ffi::CUdeviceptr,
		dst_pitch: usize,
		width_bytes: usize,
		height: usize,
	) -> Result<(), CudaError> {
		debug_assert!(
			src_offset + (src_pitch as u64 * height as u64) <= self.size,
			"copy_plane_2d out of bounds: offset={src_offset} pitch={src_pitch} height={height} buffer_size={}",
			self.size
		);

		let _guard = self.context.make_current()?;
		let copy = ffi::CUDA_MEMCPY2D {
			srcXInBytes: 0,
			srcY: 0,
			srcMemoryType: ffi::CUmemorytype::CU_MEMORYTYPE_DEVICE,
			srcHost: std::ptr::null(),
			srcDevice: self.device_ptr + src_offset,
			srcArray: std::ptr::null_mut(),
			srcPitch: src_pitch,
			dstXInBytes: 0,
			dstY: 0,
			dstMemoryType: ffi::CUmemorytype::CU_MEMORYTYPE_DEVICE,
			dstHost: std::ptr::null_mut(),
			dstDevice: dst_ptr,
			dstArray: std::ptr::null_mut(),
			dstPitch: dst_pitch,
			WidthInBytes: width_bytes,
			Height: height,
		};
		check(unsafe { ffi::cuMemcpy2D_v2(&copy) })
	}
}

impl Drop for CudaVulkanBuffer {
	fn drop(&mut self) {
		let Ok(_guard) = self.context.make_current() else {
			return;
		};
		if let Err(e) = check(unsafe { ffi::cuMemFree_v2(self.device_ptr) }) {
			tracing::warn!("cuMemFree failed while dropping CudaVulkanBuffer: {e}");
		}
		if let Err(e) = check(unsafe { ffi::cuDestroyExternalMemory(self.external_memory) }) {
			tracing::warn!("cuDestroyExternalMemory failed while dropping CudaVulkanBuffer: {e}");
		}
	}
}
