//! Pure `config.toml` merge logic behind the `/config/preview`/`/config/confirm` flow --
//! isolated from HTTP/D-Bus so it's unit-testable without a live `Webserver`/D-Bus connection.

use ugs_backend::dbus::ReconfigurableConfigDto;

/// Merge `candidate`'s fields into `raw` (an existing `config.toml`'s contents), preserving
/// every other key (`name`, `webserver`, `application`, `application_scanner`, `stream.port`)
/// untouched, and return the result re-serialized.
pub fn merge_reconfigurable_toml(raw: &str, candidate: &ReconfigurableConfigDto) -> Result<String, String> {
	let mut document: toml::Table = toml::from_str(raw).map_err(|e| format!("Failed to parse config.toml: {e}"))?;

	document.insert("address".to_string(), toml::Value::String(candidate.address.clone()));

	let mut stream = document
		.get("stream")
		.and_then(|v| v.as_table())
		.cloned()
		.unwrap_or_default();
	stream.insert(
		"timeout".to_string(),
		toml::Value::Integer(candidate.stream_timeout as i64),
	);
	stream.insert(
		"video".to_string(),
		toml::Value::try_from(&candidate.video).map_err(|e| format!("Failed to serialize video config: {e}"))?,
	);
	stream.insert(
		"audio".to_string(),
		toml::Value::try_from(&candidate.audio).map_err(|e| format!("Failed to serialize audio config: {e}"))?,
	);
	stream.insert(
		"control".to_string(),
		toml::Value::try_from(&candidate.control).map_err(|e| format!("Failed to serialize control config: {e}"))?,
	);
	document.insert("stream".to_string(), toml::Value::Table(stream));

	document.insert(
		"compositor".to_string(),
		toml::Value::try_from(&candidate.compositor)
			.map_err(|e| format!("Failed to serialize compositor config: {e}"))?,
	);

	toml::to_string_pretty(&document).map_err(|e| format!("Failed to serialize config.toml: {e}"))
}

#[cfg(test)]
#[path = "tests/merge.rs"]
mod tests;
