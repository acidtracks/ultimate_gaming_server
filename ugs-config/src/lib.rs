//! Atomic `config.toml` read/write and the pure config-merge logic behind the
//! `/config/preview`/`/config/confirm` reconfiguration flow. No HTTP/D-Bus types here --
//! see `ugs-protocol` for the request handlers that call into this crate.
//!
//! `config.toml` is read by *both* services at startup with no single owner (each has its own
//! private `Config` struct that ignores fields it doesn't need) -- a bad write here is a
//! full-outage risk (neither process would come back up), not a degraded-feature risk. Every
//! write refreshes a `.bak` copy first, and reads fall back to it if the primary file is
//! missing, unreadable, or fails to parse as TOML at all (e.g. a write that was interrupted
//! mid-way through, before an atomic rename could apply).

use std::io::Write as _;
use std::path::{Path, PathBuf};

pub mod merge;

fn backup_path(path: &Path) -> PathBuf {
	let mut backup = path.as_os_str().to_owned();
	backup.push(".bak");
	PathBuf::from(backup)
}

/// Read `path`, falling back to `<path>.bak` if the primary file is missing, unreadable, or
/// isn't valid TOML at all. Returns raw file contents -- the caller still parses them into
/// whatever shape it expects.
pub fn read_with_fallback(path: &Path) -> Result<String, String> {
	match std::fs::read_to_string(path) {
		Ok(contents) if toml::from_str::<toml::Value>(&contents).is_ok() => return Ok(contents),
		Ok(_) => tracing::error!(
			"{} exists but is not valid TOML, falling back to backup",
			path.display()
		),
		Err(e) => tracing::error!("Failed to read {}: {e}, falling back to backup", path.display()),
	}
	let backup = backup_path(path);
	std::fs::read_to_string(&backup).map_err(|e| format!("Failed to read backup {}: {e}", backup.display()))
}

/// Atomically overwrite `path` with `contents`: write to a temp file in the same directory,
/// `fsync` it, then `rename` over the target (atomic on the same filesystem, so a crash
/// mid-write never leaves a truncated `config.toml` behind). Refreshes `<path>.bak` with the
/// file's current (pre-write) contents first, but only if those contents still parse as valid
/// TOML -- never overwrite a good backup with a bad one.
pub fn atomic_write(path: &Path, contents: &str) -> Result<(), String> {
	if let Ok(previous) = std::fs::read_to_string(path) {
		if toml::from_str::<toml::Value>(&previous).is_ok() {
			let backup = backup_path(path);
			std::fs::write(&backup, &previous)
				.map_err(|e| format!("Failed to refresh backup {}: {e}", backup.display()))?;
		}
	}

	let dir = path
		.parent()
		.ok_or_else(|| format!("{} has no parent directory", path.display()))?;
	let tmp_name = format!(
		".{}.tmp-{}",
		path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
		std::process::id()
	);
	let tmp_path = dir.join(tmp_name);

	{
		let mut file = std::fs::File::create(&tmp_path)
			.map_err(|e| format!("Failed to create temp file {}: {e}", tmp_path.display()))?;
		file.write_all(contents.as_bytes())
			.map_err(|e| format!("Failed to write temp file {}: {e}", tmp_path.display()))?;
		file.sync_all()
			.map_err(|e| format!("Failed to fsync temp file {}: {e}", tmp_path.display()))?;
	}

	std::fs::rename(&tmp_path, path).map_err(|e| format!("Failed to rename temp file over {}: {e}", path.display()))?;
	Ok(())
}

#[cfg(test)]
#[path = "tests/lib.rs"]
mod tests;
