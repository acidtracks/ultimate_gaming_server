//! The NVENC (FFmpeg + CUDA) video encoder backend, self-contained: the encoder wrapper
//! itself, its adapter onto the crate-wide [`crate::encode::AnyVideoEncoder`] enum, and the
//! CUDA driver interop that gives it a zero-copy input path. Mirrors how the Vulkan backend's
//! implementation lives in its own per-stage `vulkan.rs` files (`import::vulkan`,
//! `convert::vulkan`, `encode::vulkan`) -- everything NVENC-specific lives here instead of
//! being scattered across the crate.

mod encoder;

pub(crate) mod adapter;
pub mod cuda;

pub use encoder::*;
