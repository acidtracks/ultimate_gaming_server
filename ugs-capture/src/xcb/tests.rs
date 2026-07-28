use super::*;

#[test]
fn get_window_attributes_reply_layout_matches_xcb() {
	assert_eq!(std::mem::size_of::<XcbGetWindowAttributesReply>(), 44);
	assert_eq!(std::mem::offset_of!(XcbGetWindowAttributesReply, map_state), 26);
	assert_eq!(std::mem::offset_of!(XcbGetWindowAttributesReply, override_redirect), 27);
}
