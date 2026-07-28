use super::ImportParams;
use crate::frame::{ExportedFrame, ExportedPlane};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

fn frame(fd: i32, offset: u32, stride: u32, format: u32) -> ExportedFrame {
	ExportedFrame {
		planes: vec![ExportedPlane { fd, offset, stride }],
		format,
		modifier: 0xdead,
		width: 1920,
		height: 1080,
		created_at: Instant::now(),
		buffer_index: 0,
		consumed: Arc::new(AtomicBool::new(false)),
		color_space: Default::default(),
		hdr_metadata: None,
	}
}

#[test]
fn import_params_match_for_identical_buffer() {
	let a = ImportParams::new(&frame(42, 0, 7680, 0x3231_3241));
	let b = ImportParams::new(&frame(42, 0, 7680, 0x3231_3241));
	assert_eq!(a, b);
}

#[test]
fn import_params_detect_format_change_on_recycled_fd() {
	let nv12 = ImportParams::new(&frame(42, 0, 7680, 0x3231_3241));
	let p010 = ImportParams::new(&frame(42, 0, 15360, 0x3130_3150));
	assert_ne!(nv12, p010);
}
