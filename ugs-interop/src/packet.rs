//! Backend-agnostic encoded video packet type.

/// A single encoded packet, backend-agnostic.
pub struct EncodedPacket {
	pub data: Vec<u8>,
	pub is_key_frame: bool,
	pub pts: u64,
}
