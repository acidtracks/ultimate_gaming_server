//! NVENC (FFmpeg + CUDA) encoder backend.

use crate::nvenc::{ColorDescription, HdrStaticMetadata, NvencEncoder};

use crate::encode::{ColorDesc, EncodeError, EncodedPacket};

fn to_nvenc_color_desc(desc: ColorDesc) -> ColorDescription {
	match desc {
		ColorDesc::Bt709 => ColorDescription::Bt709,
		ColorDesc::Bt2020Pq => ColorDescription::Bt2020Pq,
	}
}

fn convert_packets(packets: Vec<crate::nvenc::EncodedPacket>) -> Vec<EncodedPacket> {
	packets
		.into_iter()
		.map(|p| EncodedPacket {
			data: p.data,
			is_key_frame: p.is_key_frame,
			pts: p.pts,
		})
		.collect()
}

pub struct NvencEncoderAdapter {
	encoder: NvencEncoder,
}

impl NvencEncoderAdapter {
	pub fn new(encoder: NvencEncoder) -> Self {
		Self { encoder }
	}

	pub fn request_idr(&mut self) {
		self.encoder.request_idr();
	}

	pub fn set_color_description(&mut self, desc: ColorDesc) -> Result<(), String> {
		self.encoder.set_color_description(to_nvenc_color_desc(desc))
	}

	pub fn encode(
		&mut self,
		bytes: &[u8],
		hdr_metadata: Option<HdrStaticMetadata>,
	) -> Result<Vec<EncodedPacket>, EncodeError> {
		self.encoder
			.encode(bytes, hdr_metadata)
			.map(convert_packets)
			// NVENC has no equivalent to Vulkan device-lost detection today —
			// every error is treated as recoverable (logged and the frame skipped).
			.map_err(EncodeError::Recoverable)
	}

	pub fn encode_zero_copy(
		&mut self,
		cuda_buffer: &crate::nvenc::cuda::CudaVulkanBuffer,
		hdr_metadata: Option<HdrStaticMetadata>,
	) -> Result<Vec<EncodedPacket>, EncodeError> {
		self.encoder
			.encode_zero_copy(cuda_buffer, hdr_metadata)
			.map(convert_packets)
			.map_err(EncodeError::Recoverable)
	}

	pub fn flush(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
		self.encoder
			.flush()
			.map(convert_packets)
			.map_err(EncodeError::Recoverable)
	}
}
