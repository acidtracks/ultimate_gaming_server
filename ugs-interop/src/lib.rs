//! Neutral data-contract types shared across the capture/compositor/encoder/network
//! process and crate boundaries. Zero Vulkan/GPU/network dependencies — plain data
//! and enums only.

pub mod frame;
pub mod input;
pub mod keys;
pub mod packet;
pub mod reconfigure;
pub mod shutdown;
