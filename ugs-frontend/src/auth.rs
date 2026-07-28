//! Password hashing (argon2) and in-memory session tokens.
//!
//! Sessions are process-local: a restart invalidates every logged-in browser, which is an
//! acceptable trade for a single-admin LAN tool and avoids needing any persistent session
//! store.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rand::rngs::OsRng;
use rand::RngCore;

/// How long a session stays valid after login, refreshed on every authenticated request.
const SESSION_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Hash a plaintext password for storage in `config.toml`'s `admin.password_hash`.
pub fn hash_password(password: &str) -> Result<String, String> {
	let salt = SaltString::generate(&mut OsRng);
	Argon2::default()
		.hash_password(password.as_bytes(), &salt)
		.map(|hash| hash.to_string())
		.map_err(|e| format!("Failed to hash password: {e}"))
}

/// Verify a plaintext password against a stored hash (as produced by [`hash_password`]).
pub fn verify_password(password: &str, hash: &str) -> bool {
	let Ok(parsed_hash) = PasswordHash::new(hash) else {
		tracing::error!("Stored password hash is not valid argon2 -- rejecting login.");
		return false;
	};
	Argon2::default().verify_password(password.as_bytes(), &parsed_hash).is_ok()
}

fn new_session_token() -> String {
	let mut bytes = [0u8; 32];
	OsRng.fill_bytes(&mut bytes);
	hex::encode(bytes)
}

/// In-memory session-token store. Cheap to clone (shares the underlying map).
#[derive(Clone, Default)]
pub struct Sessions {
	tokens: Arc<RwLock<HashMap<String, Instant>>>,
}

impl Sessions {
	pub fn new() -> Self {
		Self::default()
	}

	/// Create a new session and return its token (to be set as a cookie value).
	pub fn create(&self) -> String {
		let token = new_session_token();
		if let Ok(mut tokens) = self.tokens.write() {
			tokens.insert(token.clone(), Instant::now() + SESSION_TTL);
		}
		token
	}

	/// Whether `token` is a currently-valid session. Expired entries are lazily evicted.
	pub fn is_valid(&self, token: &str) -> bool {
		let Ok(mut tokens) = self.tokens.write() else {
			return false;
		};
		match tokens.get(token) {
			Some(expiry) if *expiry > Instant::now() => {
				// Refresh on use so an active admin session doesn't expire mid-work.
				tokens.insert(token.to_string(), Instant::now() + SESSION_TTL);
				true
			},
			Some(_) => {
				tokens.remove(token);
				false
			},
			None => false,
		}
	}

	pub fn remove(&self, token: &str) {
		if let Ok(mut tokens) = self.tokens.write() {
			tokens.remove(token);
		}
	}
}

#[cfg(test)]
#[path = "tests/auth.rs"]
mod tests;
