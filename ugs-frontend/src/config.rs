//! Reads/writes the admin-relevant slice of the shared `config.toml`: `[admin]` (this
//! service's own settings), `name`/`address`, and the application list. Works at the raw
//! `toml::Table` level so untouched keys (`webserver`, `stream`, `compositor`,
//! `application_scanner`) are preserved byte-for-byte on save -- same pattern as
//! `ugs_config::merge`.

use std::path::Path;

use serde::{Deserialize, Serialize};
use ugs_apps::ApplicationConfig;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct AdminConfig {
	pub port: u16,
	pub password_hash: Option<String>,
}

impl Default for AdminConfig {
	fn default() -> Self {
		Self {
			port: 8080,
			password_hash: None,
		}
	}
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
	pub name: String,
	pub address: String,
	pub applications: Vec<ApplicationConfig>,
	pub admin: AdminConfig,
	/// The GameStream service's plain-HTTP port (`webserver.port`) -- used to reach its
	/// `/admin-api/pending-pairings` and `/submit-pin` endpoints (see `gamestream_client`).
	pub webserver_port: u16,
}

fn load_table(path: &Path) -> Result<toml::Table, String> {
	let raw = ugs_config::read_with_fallback(path)?;
	toml::from_str(&raw).map_err(|e| format!("Failed to parse config.toml: {e}"))
}

fn section<T: for<'de> Deserialize<'de> + Default>(table: &toml::Table, key: &str) -> Result<T, String> {
	table
		.get(key)
		.cloned()
		.map(|value| value.try_into())
		.transpose()
		.map_err(|e| format!("Failed to parse '{key}' section: {e}"))
		.map(Option::unwrap_or_default)
}

pub fn load(path: &Path) -> Result<ServerConfig, String> {
	let table = load_table(path)?;

	let name = table
		.get("name")
		.and_then(|v| v.as_str())
		.unwrap_or("Ultimate Gaming Server")
		.to_string();
	let address = table.get("address").and_then(|v| v.as_str()).unwrap_or("0.0.0.0").to_string();
	let applications: Vec<ApplicationConfig> = section(&table, "application")?;
	let admin: AdminConfig = section(&table, "admin")?;
	let webserver_port = table
		.get("webserver")
		.and_then(|v| v.as_table())
		.and_then(|t| t.get("port"))
		.and_then(|v| v.as_integer())
		.and_then(|p| u16::try_from(p).ok())
		.unwrap_or(47989);

	Ok(ServerConfig {
		name,
		address,
		applications,
		admin,
		webserver_port,
	})
}

/// Overwrite just the `name`/`address` keys, leaving everything else untouched.
pub fn save_identity(path: &Path, name: &str, address: &str) -> Result<(), String> {
	let mut table = load_table(path)?;
	table.insert("name".to_string(), toml::Value::String(name.to_string()));
	table.insert("address".to_string(), toml::Value::String(address.to_string()));
	let serialized = toml::to_string_pretty(&table).map_err(|e| format!("Failed to serialize config.toml: {e}"))?;
	ugs_config::atomic_write(path, &serialized)
}

/// Overwrite just the `application` array, leaving everything else untouched.
pub fn save_applications(path: &Path, applications: &[ApplicationConfig]) -> Result<(), String> {
	let mut table = load_table(path)?;
	table.insert(
		"application".to_string(),
		toml::Value::try_from(applications).map_err(|e| format!("Failed to serialize applications: {e}"))?,
	);
	let serialized = toml::to_string_pretty(&table).map_err(|e| format!("Failed to serialize config.toml: {e}"))?;
	ugs_config::atomic_write(path, &serialized)
}

/// Overwrite just `admin.password_hash`, leaving everything else (including `admin.port`)
/// untouched.
pub fn save_admin_password_hash(path: &Path, hash: &str) -> Result<(), String> {
	let mut table = load_table(path)?;
	let mut admin = table.get("admin").and_then(|v| v.as_table()).cloned().unwrap_or_default();
	admin.insert("password_hash".to_string(), toml::Value::String(hash.to_string()));
	table.insert("admin".to_string(), toml::Value::Table(admin));
	let serialized = toml::to_string_pretty(&table).map_err(|e| format!("Failed to serialize config.toml: {e}"))?;
	ugs_config::atomic_write(path, &serialized)
}

#[cfg(test)]
#[path = "tests/config.rs"]
mod tests;
