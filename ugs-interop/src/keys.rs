//! Session encryption key material, shared between the session orchestration
//! crate (which owns key lifecycle/rotation) and the stream crate (which
//! consumes the current key via a `watch` channel to encrypt video/audio/
//! control traffic) and the D-Bus wire boundary (`*Dto` conversions).

#[derive(Clone, Debug)]
pub struct SessionKeyData {
	/// AES GCM key used for encoding video / audio / control messages.
	pub remote_input_key: Vec<u8>,

	/// AES GCM initialization vector for video / audio / control messages.
	pub remote_input_key_id: i64,
}
