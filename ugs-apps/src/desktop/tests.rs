use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::Mutex;

use tempfile::tempdir;

use super::*;

fn write_file(path: &Path, contents: &str) {
	fs::create_dir_all(path.parent().unwrap()).unwrap();
	fs::write(path, contents).unwrap();
}

static ENV_MUTEX: Mutex<()> = Mutex::new(());

fn scanner_config(directories: Vec<PathBuf>) -> DesktopApplicationScannerConfig {
	DesktopApplicationScannerConfig {
		directories,
		include_terminal: false,
		resolve_icons: true,
		pre_command: vec![],
		post_command: vec![],
		stdout: None,
		stderr: None,
		launch_timeout_secs: 10,
	}
}

#[test]
fn parses_launchable_desktop_entry() {
	let tempdir = tempdir().unwrap();
	let app_dir = tempdir.path().join("applications");
	let desktop_file = app_dir.join("test-game.desktop");
	write_file(
		&desktop_file,
		r#"
[Desktop Entry]
Type=Application
Name=Test Game
Exec=/usr/bin/example --flag %U %%done
"#,
	);

	let applications = scan_desktop_applications(&scanner_config(vec![app_dir])).unwrap();
	assert_eq!(applications.len(), 1);
	assert_eq!(applications[0].title, "Test Game");
	assert_eq!(applications[0].command, vec!["/usr/bin/example", "--flag", "%done"]);
}

#[test]
fn filters_hidden_terminal_and_invalid_entries() {
	let tempdir = tempdir().unwrap();
	let app_dir = tempdir.path().join("applications");
	write_file(
		&app_dir.join("hidden.desktop"),
		r#"
[Desktop Entry]
Type=Application
Name=Hidden
Exec=/usr/bin/hidden
Hidden=true
"#,
	);
	write_file(
		&app_dir.join("terminal.desktop"),
		r#"
[Desktop Entry]
Type=Application
Name=Terminal
Exec=/usr/bin/terminal
Terminal=true
"#,
	);
	write_file(
		&app_dir.join("link.desktop"),
		r#"
[Desktop Entry]
Type=Link
Name=Link
Exec=/usr/bin/link
"#,
	);

	let applications = scan_desktop_applications(&scanner_config(vec![app_dir])).unwrap();
	assert!(applications.is_empty());
}

#[test]
fn includes_terminal_entries_when_configured() {
	let tempdir = tempdir().unwrap();
	let app_dir = tempdir.path().join("applications");
	write_file(
		&app_dir.join("terminal.desktop"),
		r#"
[Desktop Entry]
Type=Application
Name=Terminal
Exec=/usr/bin/terminal
Terminal=true
"#,
	);

	let mut config = scanner_config(vec![app_dir]);
	config.include_terminal = true;

	let applications = scan_desktop_applications(&config).unwrap();
	assert_eq!(applications.len(), 1);
	assert_eq!(applications[0].title, "Terminal");
}

#[test]
fn includes_entries_with_failing_try_exec() {
	let tempdir = tempdir().unwrap();
	let app_dir = tempdir.path().join("applications");
	write_file(
		&app_dir.join("broken.desktop"),
		r#"
[Desktop Entry]
Type=Application
Name=Broken
Exec=/usr/bin/broken
TryExec=/definitely/missing
"#,
	);

	let applications = scan_desktop_applications(&scanner_config(vec![app_dir])).unwrap();
	assert_eq!(applications.len(), 1);
	assert_eq!(applications[0].title, "Broken");
}

#[test]
fn keeps_first_duplicate_entry() {
	let tempdir = tempdir().unwrap();
	let first_dir = tempdir.path().join("first");
	let second_dir = tempdir.path().join("second");
	let contents = r#"
[Desktop Entry]
Type=Application
Name=Duplicate
Exec=/usr/bin/duplicate --run
"#;
	write_file(&first_dir.join("duplicate.desktop"), contents);
	write_file(&second_dir.join("duplicate.desktop"), contents);

	let applications = scan_desktop_applications(&scanner_config(vec![first_dir, second_dir])).unwrap();
	assert_eq!(applications.len(), 1);
}

#[test]
fn resolves_absolute_and_named_icons() {
	let tempdir = tempdir().unwrap();
	let app_dir = tempdir.path().join("applications");
	let icon_root = tempdir.path().join("data/icons/hicolor/128x128/apps");
	let explicit_icon = tempdir.path().join("explicit.png");
	let named_icon = icon_root.join("test-icon.png");
	write_file(&explicit_icon, "png");
	write_file(&named_icon, "png");

	let _env_lock = ENV_MUTEX.lock().unwrap();
	let previous_data_home = env::var_os("XDG_DATA_HOME");
	env::set_var("XDG_DATA_HOME", tempdir.path().join("data"));

	write_file(
		&app_dir.join("explicit.desktop"),
		&format!(
			r#"
[Desktop Entry]
Type=Application
Name=Explicit Icon
Exec=/usr/bin/explicit
Icon={}
"#,
			explicit_icon.display()
		),
	);
	write_file(
		&app_dir.join("named.desktop"),
		r#"
[Desktop Entry]
Type=Application
Name=Named Icon
Exec=/usr/bin/named
Icon=test-icon
"#,
	);

	let applications = scan_desktop_applications(&scanner_config(vec![app_dir])).unwrap();
	assert_eq!(applications.len(), 2);
	let explicit_application = applications
		.iter()
		.find(|application| application.title == "Explicit Icon")
		.unwrap();
	assert_eq!(explicit_application.boxart.as_deref(), Some(explicit_icon.as_path()));

	let named_application = applications
		.iter()
		.find(|application| application.title == "Named Icon")
		.unwrap();
	assert_eq!(named_application.boxart.as_deref(), Some(named_icon.as_path()));

	match previous_data_home {
		Some(value) => env::set_var("XDG_DATA_HOME", value),
		None => env::remove_var("XDG_DATA_HOME"),
	}
}

#[test]
fn try_exec_uses_path_lookup() {
	let tempdir = tempdir().unwrap();
	let bin_dir = tempdir.path().join("bin");
	let executable = bin_dir.join("test-executable");
	write_file(&executable, "#!/bin/sh\n");

	#[cfg(unix)]
	{
		let mut permissions = fs::metadata(&executable).unwrap().permissions();
		permissions.set_mode(0o755);
		fs::set_permissions(&executable, permissions).unwrap();
	}

	let _env_lock = ENV_MUTEX.lock().unwrap();
	let previous_path = env::var_os("PATH");
	env::set_var("PATH", &bin_dir);

	let app_dir = tempdir.path().join("applications");
	write_file(
		&app_dir.join("path.desktop"),
		r#"
[Desktop Entry]
Type=Application
Name=Path Lookup
Exec=/usr/bin/ok
TryExec=test-executable
"#,
	);

	let applications = scan_desktop_applications(&scanner_config(vec![app_dir])).unwrap();
	assert_eq!(applications.len(), 1);

	match previous_path {
		Some(value) => env::set_var("PATH", value),
		None => env::remove_var("PATH"),
	}
}
