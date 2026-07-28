//! Persisted pairing state (`state.toml`): the host's own UUID and the set of paired clients.
//!
//! Paired clients used to be tracked as two independent, unlinked sets (`clients`: Moonlight's
//! per-install `uniqueid` values; `paired_certs`: TLS client-certificate SHA-256 fingerprints),
//! added together at pairing time but with no record of *which* id went with *which*
//! fingerprint. That made a real "list paired clients, unpair one" admin view impossible to
//! build correctly. `paired_clients` replaces that with a proper linked record per client.
//! The two legacy sets are kept, frozen (read-only, never written to again), so clients paired
//! before this change keep working without needing to re-pair -- see [`PersistentState::new`].
//!
//! **Two independent processes hold a `PersistentState` for the same file**: the GameStream
//! service (real pairing handshakes happen there) and `ugs-admin` (the admin UI, which mostly
//! reads this for display and occasionally unpairs/clears legacy entries). Every method here
//! re-reads the file fresh before acting instead of trusting the in-memory copy, precisely so
//! that whichever process *didn't* make the last write still sees it -- without this, e.g.
//! `ugs-admin` would keep showing whatever pairing state existed when it last started, oblivious
//! to devices paired since via the GameStream service.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// A paired client, with its Moonlight `uniqueid` linked to the TLS client-certificate
/// fingerprint it paired with -- unlike the legacy `clients`/`paired_certs` sets, this can be
/// unpaired as a single unit.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairedClient {
	pub unique_id: String,
	pub cert_fingerprint: String,
	/// Unix timestamp (seconds) of when this client completed pairing.
	pub paired_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StateData {
	unique_id: String,
	/// Legacy, frozen: pre-existing entries from before `paired_clients` existed. Never
	/// written to after this change -- only read, for backward-compatible auth checks.
	#[serde(default)]
	clients: HashSet<String>,
	/// Legacy, frozen: see `clients`.
	#[serde(default)]
	paired_certs: HashSet<String>,
	#[serde(default)]
	paired_clients: Vec<PairedClient>,
}

impl StateData {
	fn new() -> Self {
		Self {
			unique_id: uuid::Uuid::new_v4().to_string(),
			clients: Default::default(),
			paired_certs: Default::default(),
			paired_clients: Default::default(),
		}
	}
}

#[derive(Clone)]
pub struct PersistentState {
	data: Arc<RwLock<StateData>>,
	path: PathBuf,
}

impl PersistentState {
	pub fn new() -> Result<Self, ()> {
		let path = dirs::data_dir()
			.ok_or_else(|| tracing::error!("Failed to get data directory."))?
			.join("ultimate-gaming-server")
			.join("state.toml");

		let data = if path.exists() {
			let serialized =
				std::fs::read_to_string(&path).map_err(|e| tracing::error!("Failed to read state file: {e}"))?;
			let data: StateData = toml::from_str(&serialized)
				.map_err(|e| tracing::error!("Failed to parse state file at '{}': {e}", path.display()))?;

			tracing::debug!("Successfully loaded state from {:?}", path);
			tracing::trace!("State: {data:?}");

			data
		} else {
			StateData::new()
		};

		let state = Self {
			data: Arc::new(RwLock::new(data)),
			path,
		};
		state.save()?;

		Ok(state)
	}

	/// Re-read the file fresh, replacing the in-memory copy -- see the module docs for why
	/// every other method calls this first. A no-op (keeps serving the in-memory copy) if the
	/// file is momentarily missing or unparseable rather than resetting to fresh/empty state,
	/// since either would look like sudden, silent data loss to whichever process observes it.
	fn reload(&self) -> Result<(), ()> {
		if !self.path.exists() {
			return Ok(());
		}
		let serialized =
			std::fs::read_to_string(&self.path).map_err(|e| tracing::error!("Failed to read state file: {e}"))?;
		let fresh: StateData = match toml::from_str(&serialized) {
			Ok(fresh) => fresh,
			Err(e) => {
				tracing::error!("Failed to parse state file at '{}': {e}", self.path.display());
				return Ok(());
			},
		};
		let mut data = self
			.data
			.write()
			.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
		*data = fresh;
		Ok(())
	}

	pub fn get_uuid(&self) -> Result<String, ()> {
		self.reload()?;
		let data = self
			.data
			.read()
			.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
		Ok(data.unique_id.clone())
	}

	pub(crate) fn save(&self) -> Result<(), ()> {
		let data = self
			.data
			.read()
			.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
		let parent_dir = self
			.path
			.parent()
			.ok_or_else(|| tracing::warn!("Failed to get state dir for file {:?}", self.path))?;
		std::fs::create_dir_all(parent_dir).map_err(|e| tracing::warn!("Failed to create state dir: {e}"))?;

		let serialized =
			toml::to_string_pretty(&*data).map_err(|e| tracing::warn!("Failed to serialize state: {e}"))?;
		ugs_config::atomic_write(&self.path, &serialized)
			.map_err(|e| tracing::warn!("Failed to save state file: {e}"))
	}

	pub(crate) fn has_client(&self, client: String) -> Result<bool, ()> {
		self.reload()?;
		let data = self
			.data
			.read()
			.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
		Ok(data.clients.contains(&client) || data.paired_clients.iter().any(|c| c.unique_id == client))
	}

	pub(crate) fn has_paired_cert(&self, fingerprint: String) -> Result<bool, ()> {
		self.reload()?;
		let data = self
			.data
			.read()
			.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
		Ok(data.paired_certs.contains(&fingerprint) || data.paired_clients.iter().any(|c| c.cert_fingerprint == fingerprint))
	}

	/// Record a newly-paired client, linking its `uniqueid` to the TLS certificate fingerprint
	/// it just paired with. Only writes to `paired_clients` -- the legacy `clients`/
	/// `paired_certs` sets are frozen (see the module docs).
	pub(crate) fn add_paired_client(&self, unique_id: String, cert_fingerprint: String) -> Result<bool, ()> {
		self.reload()?;
		let inserted = {
			let mut data = self
				.data
				.write()
				.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
			if data.paired_clients.iter().any(|c| c.unique_id == unique_id) {
				tracing::warn!("Failed to add paired client ('{unique_id}'), already exists.");
				false
			} else {
				let paired_at = SystemTime::now()
					.duration_since(UNIX_EPOCH)
					.map(|d| d.as_secs())
					.unwrap_or(0);
				data.paired_clients.push(PairedClient {
					unique_id,
					cert_fingerprint,
					paired_at,
				});
				true
			}
		};
		if inserted {
			self.save()?;
		}
		Ok(inserted)
	}

	/// Clients paired since `paired_clients` was introduced -- each entry can be individually
	/// unpaired via [`Self::remove_paired_client`].
	pub fn list_paired_clients(&self) -> Result<Vec<PairedClient>, ()> {
		self.reload()?;
		let data = self
			.data
			.read()
			.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
		Ok(data.paired_clients.clone())
	}

	/// Raw entries from before `paired_clients` existed -- the id/fingerprint link was never
	/// recorded for these, so they can't be individually unpaired; see
	/// [`Self::clear_legacy_pairings`].
	pub fn legacy_pairings(&self) -> Result<(Vec<String>, Vec<String>), ()> {
		self.reload()?;
		let data = self
			.data
			.read()
			.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
		Ok((
			data.clients.iter().cloned().collect(),
			data.paired_certs.iter().cloned().collect(),
		))
	}

	/// Remove a single client added since `paired_clients` was introduced. Returns `false` if
	/// no such client is on record.
	pub fn remove_paired_client(&self, unique_id: &str) -> Result<bool, ()> {
		self.reload()?;
		let removed = {
			let mut data = self
				.data
				.write()
				.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
			let before = data.paired_clients.len();
			data.paired_clients.retain(|c| c.unique_id != unique_id);
			data.paired_clients.len() != before
		};
		if removed {
			self.save()?;
		}
		Ok(removed)
	}

	/// Bulk-forget every legacy (pre-`paired_clients`) entry at once -- see
	/// [`Self::legacy_pairings`] for why these can't be removed individually. Devices affected
	/// will need to re-pair, after which they're tracked properly.
	pub fn clear_legacy_pairings(&self) -> Result<(), ()> {
		self.reload()?;
		{
			let mut data = self
				.data
				.write()
				.map_err(|poison| tracing::error!("RwLock poisoned: {poison}"))?;
			data.clients.clear();
			data.paired_certs.clear();
		}
		self.save()
	}
}
