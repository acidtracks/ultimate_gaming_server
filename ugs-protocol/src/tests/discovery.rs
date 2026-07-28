use super::*;

#[test]
fn unspecified_ipv6_advertises_all() {
	assert_eq!(advertise_mode("::"), Advertise::All);
}

#[test]
fn unspecified_ipv4_advertises_ipv4_only() {
	assert_eq!(advertise_mode("0.0.0.0"), Advertise::Ipv4Only);
}

#[test]
fn specific_ipv4_is_fixed() {
	assert_eq!(
		advertise_mode("192.168.1.5"),
		Advertise::Fixed("192.168.1.5".parse().unwrap())
	);
}

#[test]
fn specific_ipv6_is_fixed() {
	assert_eq!(
		advertise_mode("fd12:3456::1"),
		Advertise::Fixed("fd12:3456::1".parse().unwrap())
	);
}

#[test]
fn hostname_falls_back_to_all() {
	assert_eq!(advertise_mode("localhost"), Advertise::All);
}
