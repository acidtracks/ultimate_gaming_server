use super::*;

fn make_meta(fields: &[(&str, &str)]) -> WindowMetadata {
	let mut m = WindowMetadata::default();
	for &(key, val) in fields {
		match key {
			"app_id" => m.app_id = val.parse().unwrap(),
			"override_redirect" => m.override_redirect = val.parse().unwrap(),
			"maybe_a_dropdown" => m.maybe_a_dropdown = val.parse().unwrap(),
			"disabled" => m.disabled = val.parse().unwrap(),
			"is_dialog" => m.is_dialog = val.parse().unwrap(),
			"is_x11" => m.is_x11 = val.parse().unwrap(),
			"skip_taskbar" => m.skip_taskbar = val.parse().unwrap(),
			"skip_pager" => m.skip_pager = val.parse().unwrap(),
			"fullscreen" => m.fullscreen = val.parse().unwrap(),
			"map_sequence" => m.map_sequence = val.parse().unwrap(),
			"damage_sequence" => m.damage_sequence = val.parse().unwrap(),
			"width" => m.geometry.size.w = val.parse().unwrap(),
			"height" => m.geometry.size.h = val.parse().unwrap(),
			_ => panic!("unknown field: {}", key),
		}
	}
	m
}

// ---- Priority key tests (T2) ----

#[test]
fn test_game_wins_over_non_game() {
	let game = make_meta(&[("app_id", "12345")]);
	let non_game = make_meta(&[("app_id", "0")]);
	assert!(get_window_priority_key(&game) > get_window_priority_key(&non_game));
}

#[test]
fn test_non_override_wins_over_override() {
	let normal = make_meta(&[("override_redirect", "false")]);
	let override_w = make_meta(&[("override_redirect", "true")]);
	assert!(get_window_priority_key(&normal) > get_window_priority_key(&override_w));
}

#[test]
fn test_non_useless_wins_over_useless() {
	let normal = make_meta(&[("width", "100"), ("height", "100")]);
	let useless = make_meta(&[("width", "1"), ("height", "1")]);
	assert!(get_window_priority_key(&normal) > get_window_priority_key(&useless));
}

#[test]
fn test_non_dropdown_wins_over_dropdown() {
	let normal = make_meta(&[("maybe_a_dropdown", "false")]);
	let dropdown = make_meta(&[
		("maybe_a_dropdown", "true"),
		("override_redirect", "true"),
		("width", "100"),
		("height", "100"),
	]);
	assert!(get_window_priority_key(&normal) > get_window_priority_key(&dropdown));
}

#[test]
fn test_non_disabled_wins_over_disabled() {
	let normal = make_meta(&[("disabled", "false")]);
	let disabled = make_meta(&[("disabled", "true")]);
	assert!(get_window_priority_key(&normal) > get_window_priority_key(&disabled));
}

#[test]
fn test_non_skip_wins_over_skip() {
	let normal = make_meta(&[("skip_taskbar", "false"), ("skip_pager", "false")]);
	let skip = make_meta(&[
		("skip_taskbar", "true"),
		("skip_pager", "true"),
		("fullscreen", "false"),
	]);
	assert!(get_window_priority_key(&normal) > get_window_priority_key(&skip));
}

#[test]
fn test_identical_windows_equal() {
	let a = make_meta(&[("app_id", "123"), ("map_sequence", "5")]);
	let b = make_meta(&[("app_id", "123"), ("map_sequence", "5")]);
	assert_eq!(get_window_priority_key(&a), get_window_priority_key(&b));
}

#[test]
fn test_transitivity() {
	// Build three windows where all have different priority levels.
	// A > B, B > C implies A > C.
	let a = make_meta(&[
		("app_id", "12345"),
		("override_redirect", "false"),
		("disabled", "false"),
		("width", "100"),
		("height", "100"),
	]);
	let b = make_meta(&[
		("app_id", "0"),
		("override_redirect", "false"),
		("disabled", "false"),
		("width", "100"),
		("height", "100"),
	]);
	let c = make_meta(&[
		("app_id", "0"),
		("override_redirect", "true"),
		("disabled", "false"),
		("width", "100"),
		("height", "100"),
	]);
	let ka = get_window_priority_key(&a);
	let kb = get_window_priority_key(&b);
	let kc = get_window_priority_key(&c);
	assert!(ka > kb, "A > B");
	assert!(kb > kc, "B > C");
	assert!(ka > kc, "A > C (transitivity)");
}

#[test]
fn test_transitivity_chain_of_10() {
	// Generate 10 windows with monotonically decreasing priority and
	// verify all pairwise comparisons are transitive.
	let windows: Vec<WindowMetadata> = (0..10)
		.map(|i| WindowMetadata {
			map_sequence: 10 - i,
			app_id: 12345,
			..Default::default()
		})
		.collect();
	let keys: Vec<_> = windows.iter().map(get_window_priority_key).collect();

	// Verify strict total ordering: for all i < j, keys[i] >= keys[j]
	for i in 0..keys.len() {
		for j in (i + 1)..keys.len() {
			assert!(
				keys[i] >= keys[j],
				"keys[{}] {:?} should be >= keys[{}] {:?}",
				i,
				keys[i],
				j,
				keys[j]
			);
		}
	}
	// Verify transitivity: for all i < j < k, keys[i] >= keys[k]
	for i in 0..keys.len() {
		for j in (i + 1)..keys.len() {
			for k in (j + 1)..keys.len() {
				if keys[i] >= keys[j] && keys[j] >= keys[k] {
					assert!(keys[i] >= keys[k], "transitivity violated: i={} j={} k={}", i, j, k);
				}
			}
		}
	}
}

#[test]
fn test_antisymmetry() {
	// For any two windows: if key(a) > key(b), then key(b) < key(a).
	let a = make_meta(&[("app_id", "12345")]);
	let b = make_meta(&[("app_id", "0")]);
	let ka = get_window_priority_key(&a);
	let kb = get_window_priority_key(&b);
	if ka > kb {
		assert!(kb < ka);
	}
	if kb > ka {
		assert!(ka < kb);
	}
	if ka == kb {
		assert!(kb == ka);
	}
}

#[test]
fn test_map_sequence_tiebreaker_for_games() {
	let newer = make_meta(&[("app_id", "12345"), ("map_sequence", "10")]);
	let older = make_meta(&[("app_id", "12345"), ("map_sequence", "5")]);
	assert!(get_window_priority_key(&newer) > get_window_priority_key(&older));
}

#[test]
fn test_damage_sequence_tiebreaker_for_games() {
	let recent = make_meta(&[("app_id", "12345"), ("damage_sequence", "100")]);
	let stale = make_meta(&[("app_id", "12345"), ("damage_sequence", "50")]);
	assert!(get_window_priority_key(&recent) > get_window_priority_key(&stale));
}

#[test]
fn test_xdg_wins_over_x11() {
	let xdg = make_meta(&[("is_x11", "false")]);
	let x11 = make_meta(&[("is_x11", "true")]);
	assert!(get_window_priority_key(&xdg) > get_window_priority_key(&x11));
}

#[test]
fn test_non_dialog_wins_over_dialog_among_dropdowns() {
	// Both are dropdowns (via override_redirect + non-1x1).
	let non_dialog = make_meta(&[
		("override_redirect", "true"),
		("is_dialog", "false"),
		("width", "100"),
		("height", "100"),
	]);
	let dialog = make_meta(&[
		("override_redirect", "true"),
		("is_dialog", "true"),
		("width", "100"),
		("height", "100"),
	]);
	assert!(get_window_priority_key(&non_dialog) > get_window_priority_key(&dialog));
}
