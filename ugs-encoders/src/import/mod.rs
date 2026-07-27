//! Frame import backends.
//!
//! Only a Vulkan/DMA-BUF importer exists today; the [`crate::VideoImportBackend`]
//! config knob and this module boundary exist so a future backend (e.g. a CUDA-native
//! importer) can be added without touching the rest of the pipeline.

mod vulkan;

pub use vulkan::VulkanFrameImporter;

use pixelforge::{InputFormat, VideoContext};

use crate::frame::ExportedFrame;
use crate::ResolvedVideoImportBackend;

/// A frame imported and ready for color conversion.
pub struct ImportedFrame {
	pub image: ash::vk::Image,
	pub layout: ash::vk::ImageLayout,
	pub input_format: InputFormat,
}

/// The active frame-import backend for a session.
pub enum AnyFrameImporter {
	Vulkan(VulkanFrameImporter),
}

impl AnyFrameImporter {
	pub fn new(backend: ResolvedVideoImportBackend, context: VideoContext) -> Result<Self, String> {
		match backend {
			ResolvedVideoImportBackend::Vulkan => Ok(Self::Vulkan(VulkanFrameImporter::new(context)?)),
		}
	}

	pub fn import_or_reuse(&mut self, frame: &ExportedFrame) -> Result<ImportedFrame, String> {
		match self {
			Self::Vulkan(importer) => importer.import_or_reuse(frame),
		}
	}
}
