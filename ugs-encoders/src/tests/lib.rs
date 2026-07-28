use super::is_device_lost;
use ash::vk;
use pixelforge::PixelForgeError;

#[test]
fn device_lost_is_detected_in_both_error_shapes() {
	// Structured variant.
	assert!(is_device_lost(&PixelForgeError::Vulkan(vk::Result::ERROR_DEVICE_LOST)));
	// String variant: pixelforge wraps the vk::Result display text, e.g.
	// CommandBuffer("The logical device has been lost. See <...>") —
	// the shape observed when a stale DMA-BUF import faults the GPU.
	assert!(is_device_lost(&PixelForgeError::CommandBuffer(
		vk::Result::ERROR_DEVICE_LOST.to_string()
	)));
}

#[test]
fn recoverable_errors_are_not_device_lost() {
	assert!(!is_device_lost(&PixelForgeError::Vulkan(vk::Result::TIMEOUT)));
	assert!(!is_device_lost(&PixelForgeError::CommandBuffer(
		"submit failed".to_string()
	)));
}
