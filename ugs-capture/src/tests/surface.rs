use super::*;

#[test]
fn ext_name_roundtrip() {
	let name = ext_name(b"VK_EXT_hdr_metadata\0");
	let cstr = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) };
	assert_eq!(cstr.to_bytes(), b"VK_EXT_hdr_metadata");
}

#[test]
fn ext_name_zero_padded() {
	let name = ext_name(b"X\0");
	assert_eq!(name[0], b'X' as std::ffi::c_char);
	assert_eq!(name[1], 0);
	assert_eq!(name[255], 0);
}

#[test]
fn hdr_formats_are_non_empty() {
	assert!(!HDR_FORMATS.is_empty());
}

#[test]
fn layer_extensions_are_non_empty() {
	assert!(!LAYER_EXTENSIONS.is_empty());
}
