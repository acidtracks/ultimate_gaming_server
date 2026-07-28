use super::*;

fn test_metadata() -> HdrMetadata {
	HdrMetadata {
		display_primaries: [
			(34000, 16000), // Red
			(13250, 34500), // Green
			(7500, 3000),   // Blue
		],
		white_point: (15635, 16450),
		max_luminance: 10_000_000, // 1000 nits
		min_luminance: 500,        // 0.05 nits
		max_cll: 1000,
		max_fall: 400,
	}
}

#[test]
fn test_mdcv_sei_payload_h264_rgb_order() {
	let m = test_metadata();
	let payload = build_mdcv_sei_payload(&m, false);
	assert_eq!(payload.len(), 24);

	// H.264: RGB order. Red first.
	assert_eq!(&payload[0..2], &34000u16.to_be_bytes()); // Red x
	assert_eq!(&payload[2..4], &16000u16.to_be_bytes()); // Red y
	assert_eq!(&payload[4..6], &13250u16.to_be_bytes()); // Green x
	assert_eq!(&payload[6..8], &34500u16.to_be_bytes()); // Green y
}

#[test]
fn test_mdcv_sei_payload_h265_gbr_order() {
	let m = test_metadata();
	let payload = build_mdcv_sei_payload(&m, true);
	assert_eq!(payload.len(), 24);

	// H.265: GBR order. Green first.
	assert_eq!(&payload[0..2], &13250u16.to_be_bytes()); // Green x
	assert_eq!(&payload[2..4], &34500u16.to_be_bytes()); // Green y
	assert_eq!(&payload[4..6], &7500u16.to_be_bytes()); // Blue x
	assert_eq!(&payload[6..8], &3000u16.to_be_bytes()); // Blue y
	assert_eq!(&payload[8..10], &34000u16.to_be_bytes()); // Red x
	assert_eq!(&payload[10..12], &16000u16.to_be_bytes()); // Red y
}

#[test]
fn test_clli_sei_payload() {
	let m = test_metadata();
	let payload = build_clli_sei_payload(&m);
	assert_eq!(payload.len(), 4);
	assert_eq!(&payload[0..2], &1000u16.to_be_bytes()); // MaxCLL
	assert_eq!(&payload[2..4], &400u16.to_be_bytes()); // MaxFALL
}

#[test]
fn test_h265_sei_nal_structure() {
	let m = test_metadata();
	let mdcv_payload = build_mdcv_sei_payload(&m, true);
	let nal = build_sei_nal(137, &mdcv_payload, true);

	// Should start with 4-byte start code.
	assert_eq!(&nal[0..4], &[0, 0, 0, 1]);
	// H.265 PREFIX_SEI NAL header.
	assert_eq!(nal[4], 0x4E); // (39 << 1) = 78 = 0x4E
	assert_eq!(nal[5], 0x01); // nuh_temporal_id_plus1 = 1
						   // SEI payload type = 137.
	assert_eq!(nal[6], 137);
	// SEI payload size = 24.
	assert_eq!(nal[7], 24);
}

#[test]
fn test_h264_sei_nal_structure() {
	let m = test_metadata();
	let clli_payload = build_clli_sei_payload(&m);
	let nal = build_sei_nal(144, &clli_payload, false);

	// Start code.
	assert_eq!(&nal[0..4], &[0, 0, 0, 1]);
	// H.264 SEI NAL type.
	assert_eq!(nal[4], 0x06);
	// SEI payload type = 144.
	assert_eq!(nal[5], 144);
	// SEI payload size = 4.
	assert_eq!(nal[6], 4);
}

#[test]
fn test_rbsp_escape() {
	// No escaping needed.
	assert_eq!(rbsp_escape(&[0x01, 0x02, 0x03]), vec![0x01, 0x02, 0x03]);

	// 00 00 00 → 00 00 03 00
	assert_eq!(rbsp_escape(&[0x00, 0x00, 0x00]), vec![0x00, 0x00, 0x03, 0x00]);

	// 00 00 01 → 00 00 03 01
	assert_eq!(rbsp_escape(&[0x00, 0x00, 0x01]), vec![0x00, 0x00, 0x03, 0x01]);

	// 00 00 02 → 00 00 03 02
	assert_eq!(rbsp_escape(&[0x00, 0x00, 0x02]), vec![0x00, 0x00, 0x03, 0x02]);

	// 00 00 03 → 00 00 03 03
	assert_eq!(rbsp_escape(&[0x00, 0x00, 0x03]), vec![0x00, 0x00, 0x03, 0x03]);

	// 00 00 04 is NOT escaped (only 00-03 trigger it).
	assert_eq!(rbsp_escape(&[0x00, 0x00, 0x04]), vec![0x00, 0x00, 0x04]);

	// Multiple occurrences.
	assert_eq!(
		rbsp_escape(&[0x00, 0x00, 0x01, 0x00, 0x00, 0x00]),
		vec![0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x03, 0x00]
	);

	// Three consecutive zeros: first two trigger escape at third, then
	// the counter resets so the later zero doesn't trigger again.
	assert_eq!(
		rbsp_escape(&[0x00, 0x00, 0x00, 0x00]),
		vec![0x00, 0x00, 0x03, 0x00, 0x00]
	);
}

#[test]
fn test_leb128_encode_decode() {
	let mut buf = Vec::new();
	leb128_encode(&mut buf, 127);
	assert_eq!(buf, vec![127]);

	buf.clear();
	leb128_encode(&mut buf, 128);
	assert_eq!(buf, vec![0x80, 0x01]);

	let (val, consumed) = leb128_decode(&[127]);
	assert_eq!(val, 127);
	assert_eq!(consumed, 1);

	let (val, consumed) = leb128_decode(&[0x80, 0x01]);
	assert_eq!(val, 128);
	assert_eq!(consumed, 2);
}

#[test]
fn test_find_first_vcl_nal_h265() {
	// SPS NAL (type 33) + VPS NAL (type 32) + VCL NAL (type 1).
	let mut data = Vec::new();
	// SPS: start code + type 33 = (33 << 1) | 0 = 0x42, 0x01
	data.extend_from_slice(&[0, 0, 0, 1, 0x42, 0x01, 0xAA]);
	// VCL type 1: (1 << 1) = 0x02
	let vcl_pos = data.len();
	data.extend_from_slice(&[0, 0, 0, 1, 0x02, 0x01, 0xBB, 0xCC]);

	assert_eq!(find_first_vcl_nal(&data, true), vcl_pos);
}

#[test]
fn test_inject_h265_inserts_before_vcl() {
	let m = test_metadata();
	// Minimal H.265 bitstream: SPS + VCL.
	let mut data = Vec::new();
	data.extend_from_slice(&[0, 0, 0, 1, 0x42, 0x01, 0xAA]); // SPS
	data.extend_from_slice(&[0, 0, 0, 1, 0x02, 0x01, 0xBB]); // VCL

	let result = inject_hdr_metadata(&data, &m, VideoFormat::Hevc);
	assert!(result.len() > data.len());

	// The SPS should still be at the start.
	assert_eq!(&result[0..4], &[0, 0, 0, 1]);
	assert_eq!(result[4], 0x42); // SPS type

	// The VCL should still be present at the end.
	let vcl_pos = result.len() - 7;
	assert_eq!(&result[vcl_pos..vcl_pos + 4], &[0, 0, 0, 1]);
	assert_eq!(result[vcl_pos + 4], 0x02); // VCL type 1
}

#[test]
fn test_av1_obu_structure() {
	let m = test_metadata();
	let cll_obu = build_av1_cll_obu(&m);

	// OBU header: type=5 (metadata), has_size=1.
	assert_eq!(cll_obu[0], (5 << 3) | 0x02);

	let mdcv_obu = build_av1_mdcv_obu(&m);
	assert_eq!(mdcv_obu[0], (5 << 3) | 0x02);
}
