//! CUDA driver API interop for the NVENC encoder backend.
//!
//! Two independent interop paths live here:
//! - [`import`]/[`CudaImporter`]: imports a *foreign* (GBM/DRM-KMS) DMA-BUF
//!   directly into CUDA. Verified **not to work** on this GPU/driver
//!   (`CU_DEVICE_ATTRIBUTE_DMA_BUF_SUPPORTED == 0` — NVIDIA's CUDA driver
//!   doesn't support importing a dma-buf fd created by another driver).
//!   Kept for reference/tests in case a future driver lifts this.
//! - [`vulkan_interop`]/[`CudaVulkanBuffer`]: imports memory *Vulkan itself*
//!   allocated and exported via `OPAQUE_FD` — a different, same-vendor
//!   interop capability that **does** work on this GPU/driver (verified
//!   empirically) and is what actually eliminates the host round-trip in
//!   `NvencEncoder`'s zero-copy path.

pub mod ffi;

mod context;
mod import;
mod vulkan_interop;

pub use context::{CudaContext, CudaContextGuard};
pub use ffi::CudaError;
pub use import::{CudaExternalBuffer, CudaImporter};
pub use vulkan_interop::CudaVulkanBuffer;
