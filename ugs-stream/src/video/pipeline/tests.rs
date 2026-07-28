use super::{BT2408_SDR_REFERENCE_NITS, SCRGB_REFERENCE_WHITE_NITS};

#[test]
fn sdr_reference_white_constants_match_specs() {
	// scRGB (IEC 61966-2-2): 1.0 == 80 cd/m².
	assert_eq!(SCRGB_REFERENCE_WHITE_NITS, 80.0);
	// ITU-R BT.2408: 203 cd/m² diffuse white for SDR-in-HDR.
	assert_eq!(BT2408_SDR_REFERENCE_NITS, 203.0);
}
