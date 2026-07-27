//! CUDA context lifetime management.

use super::ffi::{self, check, CudaError};
use std::sync::OnceLock;

/// Initialize the CUDA Driver API exactly once for the process, via
/// `cuInit(0)`. Safe to call repeatedly; only the first call reaches the
/// driver.
fn ensure_cuda_init() -> Result<(), CudaError> {
	static RESULT: OnceLock<ffi::CUresult> = OnceLock::new();
	let result = *RESULT.get_or_init(|| unsafe { ffi::cuInit(0) });
	check(result)
}

/// An owned CUDA primary context for one device, retained for the lifetime
/// of this struct via `cuDevicePrimaryCtxRetain`.
///
/// The primary context (rather than a newly-created one) is used so this
/// module shares the device's implicit context with anything else that might
/// retain it, instead of contending over a second context on the same
/// device. CUDA Driver API contexts are thread-local: every call into this
/// module must happen while this context is current on the calling thread,
/// via [`CudaContext::make_current`].
pub struct CudaContext {
	device: ffi::CUdevice,
	context: ffi::CUcontext,
}

impl CudaContext {
	/// Retain the primary context for CUDA device `device_index` (an
	/// ordinal, not a PCI bus ID — `0` for the first device).
	pub fn new(device_index: i32) -> Result<Self, CudaError> {
		ensure_cuda_init()?;

		let mut device: ffi::CUdevice = 0;
		check(unsafe { ffi::cuDeviceGet(&mut device, device_index) })?;

		let mut context: ffi::CUcontext = std::ptr::null_mut();
		check(unsafe { ffi::cuDevicePrimaryCtxRetain(&mut context, device) })?;

		Ok(Self { device, context })
	}

	/// Push this context current on the calling thread for the duration of
	/// the returned guard.
	pub fn make_current(&self) -> Result<CudaContextGuard<'_>, CudaError> {
		check(unsafe { ffi::cuCtxPushCurrent_v2(self.context) })?;
		Ok(CudaContextGuard { context: self })
	}
}

/// RAII guard popping the context pushed by [`CudaContext::make_current`].
pub struct CudaContextGuard<'a> {
	context: &'a CudaContext,
}

impl Drop for CudaContextGuard<'_> {
	fn drop(&mut self) {
		let _ = self.context;
		let mut popped: ffi::CUcontext = std::ptr::null_mut();
		if let Err(e) = check(unsafe { ffi::cuCtxPopCurrent_v2(&mut popped) }) {
			tracing::warn!("Failed to pop CUDA context: {e}");
		}
	}
}

impl Drop for CudaContext {
	fn drop(&mut self) {
		if let Err(e) = check(unsafe { ffi::cuDevicePrimaryCtxRelease_v2(self.device) }) {
			tracing::warn!("Failed to release CUDA primary context: {e}");
		}
	}
}
