//! GPU video encoding: DMA-BUF import, RGB→YUV color conversion, and hardware video encoding
//! (Vulkan Video Encode and NVENC backends). Consumed by `ugs-stream`'s video pipeline.

pub mod convert;
pub mod cuda;
pub mod dmabuf;
pub mod encode;
pub mod hdr_sei;
pub mod import;
pub mod nvenc;

pub use ugs_interop::frame;

use serde::{Deserialize, Serialize};

/// Whether a pixelforge error indicates Vulkan device loss.
///
/// Device loss is unrecoverable on the existing device: every subsequent GPU
/// operation fails the same way, so the encoding loop must exit (shutting the
/// session down) instead of retrying forever and freezing the stream.
pub fn is_device_lost(e: &pixelforge::PixelForgeError) -> bool {
	match e {
		pixelforge::PixelForgeError::Vulkan(result) => *result == ash::vk::Result::ERROR_DEVICE_LOST,
		// Other variants (e.g. CommandBuffer) stringify the underlying
		// vk::Result, whose ash display text is "The logical device has been
		// lost. See <...>".
		_ => e.to_string().contains("device has been lost"),
	}
}

/// Which backend to use for importing captured frames.
///
/// Only `Vulkan` (DMA-BUF import via pixelforge) exists today; the knob exists so a future
/// backend (e.g. a CUDA-native importer) can be added without another config migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoImportBackend {
	#[default]
	Auto,
	Vulkan,
}

/// Which backend to use for GPU color conversion (RGB → YUV).
///
/// Only `Vulkan` (pixelforge's compute-shader converter) exists today; see
/// [`VideoImportBackend`] for why the knob exists regardless.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoConvertBackend {
	#[default]
	Auto,
	Vulkan,
}

/// Which hardware encoder backend to use for the video stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoEncoderBackend {
	/// Automatically pick NVENC if available, otherwise fall back to Vulkan Video Encode.
	#[default]
	Auto,
	/// Force the Vulkan Video Encode (pixelforge) backend.
	Vulkan,
	/// Force the NVENC (FFmpeg + CUDA) backend.
	Nvenc,
}

/// Import backend resolved from a [`VideoImportBackend`] request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedVideoImportBackend {
	Vulkan,
}

impl ResolvedVideoImportBackend {
	pub fn resolve(requested: VideoImportBackend) -> Result<Self, String> {
		match requested {
			VideoImportBackend::Auto | VideoImportBackend::Vulkan => Ok(Self::Vulkan),
		}
	}
}

/// Convert backend resolved from a [`VideoConvertBackend`] request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedVideoConvertBackend {
	Vulkan,
}

impl ResolvedVideoConvertBackend {
	pub fn resolve(requested: VideoConvertBackend) -> Result<Self, String> {
		match requested {
			VideoConvertBackend::Auto | VideoConvertBackend::Vulkan => Ok(Self::Vulkan),
		}
	}
}

/// Encoder backend resolved from a [`VideoEncoderBackend`] request, taking `Auto` detection into account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedVideoEncoderBackend {
	Vulkan,
	Nvenc,
}

impl ResolvedVideoEncoderBackend {
	pub fn resolve(requested: VideoEncoderBackend) -> Result<Self, String> {
		match requested {
			VideoEncoderBackend::Vulkan => Ok(Self::Vulkan),
			VideoEncoderBackend::Nvenc => Ok(Self::Nvenc),
			VideoEncoderBackend::Auto => {
				if nvenc::is_available() {
					tracing::info!("Auto-detected NVENC encoder backend.");
					Ok(Self::Nvenc)
				} else {
					tracing::info!("NVENC unavailable, falling back to Vulkan Video Encode backend.");
					Ok(Self::Vulkan)
				}
			},
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoFormat {
	#[default]
	H264,
	Hevc,
	Av1,
}

impl TryFrom<u32> for VideoFormat {
	type Error = ();

	fn try_from(value: u32) -> Result<Self, Self::Error> {
		match value {
			0 => Ok(Self::H264),
			1 => Ok(Self::Hevc),
			2 => Ok(Self::Av1),
			_ => Err(()),
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoDynamicRange {
	#[default]
	Sdr,
	Hdr,
}

impl TryFrom<u32> for VideoDynamicRange {
	type Error = ();

	fn try_from(value: u32) -> Result<Self, Self::Error> {
		match value {
			0 => Ok(Self::Sdr),
			1 => Ok(Self::Hdr),
			_ => Err(()),
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoChromaSampling {
	#[default]
	Yuv420,
	Yuv444,
}

impl TryFrom<u32> for VideoChromaSampling {
	type Error = ();

	fn try_from(value: u32) -> Result<Self, Self::Error> {
		match value {
			0 => Ok(Self::Yuv420),
			1 => Ok(Self::Yuv444),
			_ => Err(()),
		}
	}
}

#[cfg(test)]
mod tests {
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
}
