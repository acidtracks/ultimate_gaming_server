use super::*;

fn temp_config_path(name: &str) -> std::path::PathBuf {
	let dir = std::env::temp_dir().join(format!("ugs-frontend-test-{name}-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	dir.join("config.toml")
}

#[test]
fn save_reconfigurable_preserves_untouched_keys_and_round_trips() {
	let path = temp_config_path("reconfigurable");
	std::fs::write(
		&path,
		"name = \"Old Name\"\naddress = \"0.0.0.0\"\n\n[webserver]\nport = 47989\n",
	)
	.unwrap();

	let candidate = ugs_backend::dbus::ReconfigurableConfigDto {
		address: "192.168.1.50".to_string(),
		stream_timeout: 45,
		video: ugs_backend::dbus::VideoStreamConfigDto {
			port: 47998,
			fec_percentage: 20,
			encoder: 2, // Nvenc
			..Default::default()
		},
		..Default::default()
	};
	save_reconfigurable(&path, "New Name", &candidate).unwrap();

	// Both what this touches and what it doesn't.
	let loaded = load(&path).unwrap();
	assert_eq!(loaded.name, "New Name");
	let raw = std::fs::read_to_string(&path).unwrap();
	assert!(raw.contains("port = 47989"));

	let reconfigurable = load_reconfigurable(&path).unwrap();
	assert_eq!(reconfigurable.address, "192.168.1.50");
	assert_eq!(reconfigurable.stream_timeout, 45);
	assert_eq!(reconfigurable.video.port, 47998);
	assert_eq!(reconfigurable.video.encoder as u8, 2);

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
