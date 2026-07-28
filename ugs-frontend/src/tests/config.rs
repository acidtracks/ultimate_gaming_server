use super::*;

fn temp_config_path(name: &str) -> std::path::PathBuf {
	let dir = std::env::temp_dir().join(format!("ugs-frontend-test-{name}-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	dir.join("config.toml")
}

#[test]
fn save_identity_preserves_other_keys() {
	let path = temp_config_path("identity");
	std::fs::write(
		&path,
		"name = \"Old Name\"\naddress = \"0.0.0.0\"\n\n[webserver]\nport = 47989\n",
	)
	.unwrap();

	save_identity(&path, "New Name", "192.168.1.50").unwrap();

	let loaded = load(&path).unwrap();
	assert_eq!(loaded.name, "New Name");
	assert_eq!(loaded.address, "192.168.1.50");

	let raw = std::fs::read_to_string(&path).unwrap();
	assert!(raw.contains("port = 47989"));

	std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

#[test]
fn save_applications_round_trips() {
	let path = temp_config_path("apps");
	std::fs::write(&path, "name = \"Test\"\naddress = \"0.0.0.0\"\n").unwrap();

	let apps = vec![ApplicationConfig {
		title: "Hades".to_string(),
		boxart: Some("/boxart/hades.jpg".into()),
		command: vec!["/usr/bin/hades".to_string()],
		pre_command: Vec::new(),
		post_command: Vec::new(),
		stdout: None,
		stderr: None,
		launch_timeout_secs: ugs_apps::default_launch_timeout(),
	}];
	save_applications(&path, &apps).unwrap();

	let loaded = load(&path).unwrap();
	assert_eq!(loaded.applications.len(), 1);
	assert_eq!(loaded.applications[0].title, "Hades");
	assert_eq!(loaded.applications[0].command, vec!["/usr/bin/hades".to_string()]);

	std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

#[test]
fn save_admin_password_hash_preserves_port() {
	let path = temp_config_path("admin-hash");
	std::fs::write(
		&path,
		"name = \"Test\"\naddress = \"0.0.0.0\"\n\n[admin]\nport = 9090\n",
	)
	.unwrap();

	save_admin_password_hash(&path, "$argon2id$fake$hash").unwrap();

	let loaded = load(&path).unwrap();
	assert_eq!(loaded.admin.port, 9090);
	assert_eq!(loaded.admin.password_hash.as_deref(), Some("$argon2id$fake$hash"));

	std::fs::remove_dir_all(path.parent().unwrap()).ok();
}
