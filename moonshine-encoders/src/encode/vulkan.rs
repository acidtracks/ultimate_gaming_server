//! Vulkan Video Encode backend (pixelforge).

use ash::vk;
use pixelforge::{ColorDescription, EncodeConfig, Encoder, PixelForgeError, VideoContext};

use super::{ColorDesc, EncodeError, EncodedPacket};

fn to_pixelforge_color_desc(desc: ColorDesc) -> ColorDescription {
	match desc {
		ColorDesc::Bt709 => ColorDescription::bt709(),
		ColorDesc::Bt2020Pq => ColorDescription::bt2020_pq(),
	}
}

fn to_encode_error(e: PixelForgeError) -> EncodeError {
	let msg = format!("{e}");
	if crate::is_device_lost(&e) {
		EncodeError::DeviceLost(msg)
	} else {
		EncodeError::Recoverable(msg)
	}
}

fn convert_packets(packets: Vec<pixelforge::EncodedPacket>) -> Vec<EncodedPacket> {
	packets
		.into_iter()
		.map(|p| EncodedPacket {
			data: p.data,
			is_key_frame: p.is_key_frame,
			pts: p.pts,
		})
		.collect()
}

pub struct VulkanEncoder {
	encoder: Encoder,
}

impl VulkanEncoder {
	pub fn new(context: VideoContext, config: EncodeConfig) -> Result<Self, String> {
		Ok(Self {
			encoder: Encoder::new(context, config).map_err(|e| format!("Failed to create encoder: {e}"))?,
		})
	}

	pub fn input_image(&self) -> vk::Image {
		self.encoder.input_image()
	}

	pub fn request_idr(&mut self) {
		self.encoder.request_idr();
	}

	pub fn set_color_description(&mut self, desc: ColorDesc) -> Result<(), String> {
		self.encoder
			.set_color_description(to_pixelforge_color_desc(desc))
			.map_err(|e| format!("{e}"))
	}

	pub fn encode(&mut self, image: vk::Image) -> Result<Vec<EncodedPacket>, EncodeError> {
		self.encoder.encode(image).map(convert_packets).map_err(to_encode_error)
	}

	pub fn flush(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
		self.encoder.flush().map(convert_packets).map_err(to_encode_error)
	}
}
