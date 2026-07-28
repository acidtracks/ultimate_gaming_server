use super::*;

#[test]
fn color_xy_zero() {
	assert_eq!(color_xy_to_u16(0.0), 0);
}

#[test]
fn color_xy_one() {
	assert_eq!(color_xy_to_u16(1.0), 50000);
}

#[test]
fn color_xy_bt2020_red() {
	// BT.2020 red primary: (0.708, 0.292)
	assert_eq!(color_xy_to_u16(0.708), 35400);
	assert_eq!(color_xy_to_u16(0.292), 14600);
}

#[test]
fn color_xy_clamps_negative() {
	assert_eq!(color_xy_to_u16(-1.0), 0);
}

#[test]
fn color_xy_clamps_overflow() {
	assert_eq!(color_xy_to_u16(2.0), 65535);
}

#[test]
fn nits_zero() {
	assert_eq!(nits_to_u16(0.0), 0);
}

#[test]
fn nits_1000() {
	assert_eq!(nits_to_u16(1000.0), 1000);
}

#[test]
fn nits_clamps_large() {
	assert_eq!(nits_to_u16(100000.0), 65535);
}

#[test]
fn nits_dark_zero() {
	assert_eq!(nits_to_u16_dark(0.0), 0);
}

#[test]
fn nits_dark_one() {
	// 1.0 cd/m² × 10000 = 10000
	assert_eq!(nits_to_u16_dark(1.0), 10000);
}

#[test]
fn nits_dark_typical_min() {
	// 0.005 cd/m² (typical OLED) × 10000 = 50
	assert_eq!(nits_to_u16_dark(0.005), 50);
}
