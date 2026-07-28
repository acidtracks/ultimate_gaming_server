//! DMA-BUF import into CUDA device memory, via the Driver API's external
//! memory interop (`cuImportExternalMemory` / `cuExternalMemoryGetMappedBuffer`).
//!
//! Mirrors [`crate::dmabuf::DmaBufImporter`]'s per-fd caching with TTL
//! eviction (same rationale: the NVIDIA WSI recycles DMA-BUF fd numbers, and
//! a hit is only trusted when the buffer's import parameters also match —
//! see that module's doc comment for the full explanation). Unlike the
//! Vulkan importer, all planes of a frame share a single DMA-BUF allocation
//! in this codebase (the compositor exports one GBM buffer per frame), so a
//! single `cuImportExternalMemory` + one whole-buffer
//! `cuExternalMemoryGetMappedBuffer` (offset 0, full size) covers every
//! plane; per-plane device pointers are then just `base_ptr + plane.offset`.

use super::context::CudaContext;
use super::ffi::{self, check};
use crate::frame::ExportedFrame;
use std::collections::HashMap;
use std::os::unix::io::RawFd;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tracing::{debug, trace};

/// How long a cached import stays resident after its last use before being
/// evicted and freed. See [`crate::dmabuf::DmaBufImporter`]'s `CACHE_TTL` for
/// the rationale (same value, same reasoning: must outlast any in-flight GPU
/// work referencing the buffer).
const CACHE_TTL: Duration = Duration::from_secs(2);

/// Sweep for stale cache entries every N `import_or_reuse` calls.
const SWEEP_INTERVAL_CALLS: u32 = 60;

/// Identifying parameters of a DMA-BUF import. A cached buffer may only be
/// reused when all of these match the new request; a mismatch on the same fd
/// means the fd number was recycled for a different buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImportParams {
	width: u32,
	height: u32,
	format: u32,
	modifier: u64,
	plane_count: usize,
	/// (offset, stride) per plane.
	plane_layouts: [(u32, u32); 4],
}

impl ImportParams {
	fn new(frame: &ExportedFrame) -> Self {
		let mut plane_layouts = [(0, 0); 4];
		for (i, p) in frame.planes.iter().take(4).enumerate() {
			plane_layouts[i] = (p.offset, p.stride);
		}
		Self {
			width: frame.width,
			height: frame.height,
			format: frame.format,
			modifier: frame.modifier,
			plane_count: frame.planes.len().min(4),
			plane_layouts,
		}
	}
}

/// A DMA-BUF imported into CUDA device memory. Covers the whole underlying
/// allocation (`size` bytes) starting at `base_ptr`; per-plane data starts at
/// `base_ptr + plane.offset` (see [`ExportedPlane`](crate::frame::ExportedPlane)).
#[derive(Debug, Clone, Copy)]
pub struct CudaExternalBuffer {
	pub base_ptr: ffi::CUdeviceptr,
	pub size: u64,
}

impl CudaExternalBuffer {
	/// Device pointer to the start of a plane at `offset` bytes into this buffer.
	pub fn plane_ptr(&self, offset: u32) -> ffi::CUdeviceptr {
		self.base_ptr + offset as ffi::CUdeviceptr
	}
}

/// Cached CUDA import for a single DMA-BUF fd.
struct CachedImport {
	external_memory: ffi::CUexternalMemory,
	buffer: CudaExternalBuffer,
	params: ImportParams,
	last_used: Instant,
}

/// Importer for DMA-BUF file descriptors into CUDA device memory.
///
/// Fully self-contained: never touches Vulkan or shares a GPU context/queue
/// with [`crate::dmabuf::DmaBufImporter`].
pub struct CudaImporter {
	context: Rc<CudaContext>,
	cache: HashMap<RawFd, CachedImport>,
	retired: Vec<CachedImport>,
	calls_since_sweep: u32,
}

impl CudaImporter {
	pub fn new(context: Rc<CudaContext>) -> Self {
		Self {
			context,
			cache: HashMap::new(),
			retired: Vec::new(),
			calls_since_sweep: 0,
		}
	}

	/// Import a frame's DMA-BUF as CUDA device memory, reusing a cached
	/// import when the same fd has been seen before with the same
	/// parameters.
	pub fn import_or_reuse(&mut self, frame: &ExportedFrame) -> Result<CudaExternalBuffer, String> {
		let Some(first_plane) = frame.planes.first() else {
			return Err("At least one DMA-BUF plane is required".to_string());
		};
		let fd = first_plane.fd;

		self.calls_since_sweep += 1;
		if self.calls_since_sweep >= SWEEP_INTERVAL_CALLS {
			self.calls_since_sweep = 0;
			self.evict_stale();
		}

		let params = ImportParams::new(frame);

		let now = Instant::now();
		if let Some(cached) = self.cache.get_mut(&fd) {
			if cached.params == params {
				cached.last_used = now;
				return Ok(cached.buffer);
			}
		}

		// A leftover entry here means the fd number was recycled for a
		// different buffer; see DmaBufImporter's doc comment. Retire it for
		// TTL-deferred destruction in case prior GPU work still uses it.
		if let Some(mut stale) = self.cache.remove(&fd) {
			debug!(
				"fd {fd} now refers to a different buffer ({:?} -> {:?}); retiring stale CUDA import",
				stale.params, params
			);
			stale.last_used = now;
			self.retired.push(stale);
		}

		debug!(
			"First CUDA import for fd {fd}: {}x{}, format={:#x}, modifier={:#x}",
			frame.width, frame.height, frame.format, frame.modifier
		);

		let (external_memory, buffer) = self.import_internal(fd)?;

		self.cache.insert(
			fd,
			CachedImport {
				external_memory,
				buffer,
				params,
				last_used: now,
			},
		);
		Ok(buffer)
	}

	/// Perform the raw CUDA import of a DMA-BUF fd. Returns the external
	/// memory handle (owning the imported fd) and a device pointer mapping
	/// the whole buffer.
	fn import_internal(&self, fd: RawFd) -> Result<(ffi::CUexternalMemory, CudaExternalBuffer), String> {
		let _guard = self.context.make_current().map_err(|e| e.to_string())?;

		// cuImportExternalMemory takes ownership of the fd on success (and
		// the caller must close it on failure) — duplicate the borrowed fd
		// so the compositor's original stays valid either way, matching
		// DmaBufImporter's handling of Vulkan's equivalent fd-ownership
		// transfer semantics.
		let dup_fd = unsafe { libc::dup(fd) };
		if dup_fd < 0 {
			return Err(format!(
				"Failed to duplicate DMA-BUF fd {fd}: {}",
				std::io::Error::last_os_error()
			));
		}

		let size = unsafe { libc::lseek64(dup_fd, 0, libc::SEEK_END) };
		if size < 0 {
			let err = std::io::Error::last_os_error();
			unsafe { libc::close(dup_fd) };
			return Err(format!("Failed to query size of DMA-BUF fd {fd}: {err}"));
		}
		// Restore the offset in case the driver reads from the current
		// position rather than treating the fd as a pure memory handle.
		unsafe { libc::lseek64(dup_fd, 0, libc::SEEK_SET) };
		let size = size as u64;

		// Built explicitly rather than `mem::zeroed()`: `type_`'s enum type
		// has no variant at discriminant 0, so an all-zero bit pattern is
		// invalid for that field (the union and `reserved` array are plain
		// integers/pointers and are fine zeroed, via their own `Default`).
		// `OPAQUE_FD` is for handles from `cuMemExportToShareableHandle`
		// (CUDA-originated memory); a fd from another subsystem (here, GBM)
		// needs the dedicated `DMABUF_FD` type instead, or the driver
		// rejects it with `CUDA_ERROR_UNKNOWN`.
		let mut handle_desc = ffi::CUDA_EXTERNAL_MEMORY_HANDLE_DESC {
			type_: ffi::CUexternalMemoryHandleType::CU_EXTERNAL_MEMORY_HANDLE_TYPE_DMABUF_FD,
			handle: Default::default(),
			size,
			flags: 0,
			reserved: [0; 16],
		};
		handle_desc.handle.fd = dup_fd;

		let mut external_memory: ffi::CUexternalMemory = std::ptr::null_mut();
		let import_result = unsafe { ffi::cuImportExternalMemory(&mut external_memory, &handle_desc) };
		if let Err(e) = check(import_result) {
			// Import failed: ownership of dup_fd was never transferred, so
			// this process must close it itself.
			unsafe { libc::close(dup_fd) };
			return Err(format!("cuImportExternalMemory failed for fd {fd}: {e}"));
		}

		let mut buffer_desc: ffi::CUDA_EXTERNAL_MEMORY_BUFFER_DESC = unsafe { std::mem::zeroed() };
		buffer_desc.offset = 0;
		buffer_desc.size = size;

		let mut base_ptr: ffi::CUdeviceptr = 0;
		if let Err(e) =
			check(unsafe { ffi::cuExternalMemoryGetMappedBuffer(&mut base_ptr, external_memory, &buffer_desc) })
		{
			unsafe { ffi::cuDestroyExternalMemory(external_memory) };
			return Err(format!("cuExternalMemoryGetMappedBuffer failed for fd {fd}: {e}"));
		}

		Ok((external_memory, CudaExternalBuffer { base_ptr, size }))
	}

	/// Drop cached entries that haven't been touched in `CACHE_TTL` and free
	/// their backing CUDA resources.
	fn evict_stale(&mut self) {
		let Ok(_guard) = self.context.make_current() else {
			return;
		};
		let cutoff = Instant::now() - CACHE_TTL;
		let destroy_if_expired = |v: &CachedImport| {
			if v.last_used < cutoff {
				free_cached_import(v);
				false
			} else {
				true
			}
		};
		let before = self.cache.len() + self.retired.len();
		self.cache.retain(|_, v| destroy_if_expired(v));
		self.retired.retain(destroy_if_expired);
		let evicted = before - self.cache.len() - self.retired.len();
		if evicted > 0 {
			trace!(
				"CudaImporter: evicted {evicted} stale cache entries, {} live",
				self.cache.len()
			);
		}
	}
}

/// Free a cached import's CUDA resources: the mapped device buffer first,
/// then the external memory object it was mapped from (required ordering
/// per the CUDA Driver API).
fn free_cached_import(cached: &CachedImport) {
	if let Err(e) = check(unsafe { ffi::cuMemFree_v2(cached.buffer.base_ptr) }) {
		tracing::warn!("cuMemFree failed while evicting CUDA import: {e}");
	}
	if let Err(e) = check(unsafe { ffi::cuDestroyExternalMemory(cached.external_memory) }) {
		tracing::warn!("cuDestroyExternalMemory failed while evicting CUDA import: {e}");
	}
}

impl Drop for CudaImporter {
	fn drop(&mut self) {
		let Ok(_guard) = self.context.make_current() else {
			return;
		};
		for cached in self.cache.drain().map(|(_, v)| v).chain(self.retired.drain(..)) {
			free_cached_import(&cached);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::ImportParams;
	use crate::frame::{ExportedFrame, ExportedPlane};
	use std::sync::atomic::AtomicBool;
	use std::sync::Arc;
	use std::time::Instant;

	fn frame(fd: i32, offset: u32, stride: u32, format: u32) -> ExportedFrame {
		ExportedFrame {
			planes: vec![ExportedPlane { fd, offset, stride }],
			format,
			modifier: 0xdead,
			width: 1920,
			height: 1080,
			created_at: Instant::now(),
			buffer_index: 0,
			consumed: Arc::new(AtomicBool::new(false)),
			color_space: Default::default(),
			hdr_metadata: None,
		}
	}

	#[test]
	fn import_params_match_for_identical_buffer() {
		let a = ImportParams::new(&frame(42, 0, 7680, 0x3231_3241));
		let b = ImportParams::new(&frame(42, 0, 7680, 0x3231_3241));
		assert_eq!(a, b);
	}

	#[test]
	fn import_params_detect_format_change_on_recycled_fd() {
		let nv12 = ImportParams::new(&frame(42, 0, 7680, 0x3231_3241));
		let p010 = ImportParams::new(&frame(42, 0, 15360, 0x3130_3150));
		assert_ne!(nv12, p010);
	}
}
