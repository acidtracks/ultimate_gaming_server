use super::*;

#[test]
fn atomic_write_then_read_round_trips() {
	let dir = std::env::temp_dir().join(format!("ugs-config-test-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	let path = dir.join("config.toml");

	atomic_write(&path, "address = \"0.0.0.0\"\n").unwrap();
	let contents = read_with_fallback(&path).unwrap();
	assert_eq!(contents, "address = \"0.0.0.0\"\n");

	std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn second_write_refreshes_backup_with_previous_good_contents() {
	let dir = std::env::temp_dir().join(format!("ugs-config-test-backup-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	let path = dir.join("config.toml");

	atomic_write(&path, "address = \"0.0.0.0\"\n").unwrap();
	atomic_write(&path, "address = \"127.0.0.1\"\n").unwrap();

	let backup = std::fs::read_to_string(dir.join("config.toml.bak")).unwrap();
	assert_eq!(backup, "address = \"0.0.0.0\"\n");

	std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn read_falls_back_to_backup_when_primary_is_corrupt() {
	let dir = std::env::temp_dir().join(format!("ugs-config-test-corrupt-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	let path = dir.join("config.toml");

	// Two good writes so a backup exists (the first write has nothing to back up yet).
	atomic_write(&path, "address = \"0.0.0.0\"\n").unwrap();
	atomic_write(&path, "address = \"0.0.0.0\"\n").unwrap();
	// Simulate a write that was interrupted before the atomic rename could apply --
	// the primary file is now truncated/corrupt garbage, but the backup is untouched.
	std::fs::write(&path, "address = \"unterminated string").unwrap();

	let contents = read_with_fallback(&path).unwrap();
	assert_eq!(contents, "address = \"0.0.0.0\"\n");

	std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn read_falls_back_to_backup_when_primary_is_missing() {
	let dir = std::env::temp_dir().join(format!("ugs-config-test-missing-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	let path = dir.join("config.toml");

	atomic_write(&path, "address = \"0.0.0.0\"\n").unwrap();
	atomic_write(&path, "address = \"127.0.0.1\"\n").unwrap();
	std::fs::remove_file(&path).unwrap();

	let contents = read_with_fallback(&path).unwrap();
	assert_eq!(contents, "address = \"0.0.0.0\"\n");

	std::fs::remove_dir_all(&dir).ok();
}
