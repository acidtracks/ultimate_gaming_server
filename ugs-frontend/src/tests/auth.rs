use super::*;

#[test]
fn correct_password_verifies() {
	let hash = hash_password("correct horse battery staple").unwrap();
	assert!(verify_password("correct horse battery staple", &hash));
}

#[test]
fn wrong_password_is_rejected() {
	let hash = hash_password("correct horse battery staple").unwrap();
	assert!(!verify_password("wrong password", &hash));
}

#[test]
fn garbage_hash_is_rejected_not_panicking() {
	assert!(!verify_password("anything", "not a valid argon2 hash"));
}

#[test]
fn sessions_created_token_is_valid_until_removed() {
	let sessions = Sessions::new();
	let token = sessions.create();
	assert!(sessions.is_valid(&token));
	sessions.remove(&token);
	assert!(!sessions.is_valid(&token));
}

#[test]
fn unknown_token_is_invalid() {
	let sessions = Sessions::new();
	assert!(!sessions.is_valid("some-token-that-was-never-issued"));
}
