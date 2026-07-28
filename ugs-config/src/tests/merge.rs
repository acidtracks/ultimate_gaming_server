use super::*;
use ugs_backend::dbus::{CompositorConfigDto, ControlStreamConfigDto, KeyboardConfigDto, VideoStreamConfigDto};

const SAMPLE_CONFIG: &str = r#"
name = "Ultimate Gaming Server"
address = "0.0.0.0"

[webserver]
port = 47989
port_https = 47984
enable_pairing = true
certificate = "$HOME/.config/ultimate-gaming-server/cert.pem"
private_key = "$HOME/.config/ultimate-gaming-server/key.pem"

[stream]
port = 48010
timeout = 60

[stream.video]
port = 47998
fec_percentage = 20
encrypt = false
log_frame_spikes = false
encoder = "auto"

[stream.audio]
port = 48000

[stream.control]
port = 47999

[[application]]
title = "Steam"
command = ["/path/to/steam-launch.sh", "steam://open/bigpicture"]
launch_timeout_secs = 2

[compositor]
hdr = true

[compositor.keyboard]
layout = "us"
variant = ""
model = ""
"#;

fn candidate_matching_sample() -> ReconfigurableConfigDto {
	ReconfigurableConfigDto {
		address: "0.0.0.0".to_string(),
		stream_timeout: 60,
		compositor: CompositorConfigDto {
			gpu: String::new(),
			hdr: true,
			keyboard: KeyboardConfigDto {
				layout: "us".to_string(),
				variant: String::new(),
				model: String::new(),
				options: String::new(),
			},
		},
		video: VideoStreamConfigDto {
			port: 47998,
			fec_percentage: 20,
			encrypt: false,
			log_frame_spikes: false,
			import: 0,
			convert: 0,
			encoder: 0,
		},
		audio: Default::default(),
		control: ControlStreamConfigDto {
			port: 47999,
			gamepad: Default::default(),
		},
	}
}

#[test]
fn merge_preserves_untouched_sections() {
	let merged = merge_reconfigurable_toml(SAMPLE_CONFIG, &candidate_matching_sample()).unwrap();
	let document: toml::Table = toml::from_str(&merged).unwrap();

	// Sections this endpoint never touches must survive byte-for-byte in structure.
	assert_eq!(document["name"].as_str(), Some("Ultimate Gaming Server"));
	assert_eq!(document["webserver"]["port"].as_integer(), Some(47989));
	assert_eq!(
		document["webserver"]["certificate"].as_str(),
		Some("$HOME/.config/ultimate-gaming-server/cert.pem")
	);
	let applications = document["application"].as_array().unwrap();
	assert_eq!(applications.len(), 1);
	assert_eq!(applications[0]["title"].as_str(), Some("Steam"));
	// stream.port isn't part of ReconfigurableConfigDto -- must survive untouched too.
	assert_eq!(document["stream"]["port"].as_integer(), Some(48010));
}

#[test]
fn merge_applies_changed_fields() {
	let mut candidate = candidate_matching_sample();
	candidate.compositor.hdr = false;
	candidate.video.encoder = 2; // Nvenc

	let merged = merge_reconfigurable_toml(SAMPLE_CONFIG, &candidate).unwrap();
	let document: toml::Table = toml::from_str(&merged).unwrap();

	assert_eq!(document["compositor"]["hdr"].as_bool(), Some(false));
	assert_eq!(document["stream"]["video"]["encoder"].as_integer(), Some(2));
}

#[test]
fn merge_output_reparses_and_round_trips_unchanged_fields() {
	// Merging with a candidate that matches SAMPLE_CONFIG exactly should be a no-op for
	// every field it touches, even after a serialize/reparse round trip.
	let merged = merge_reconfigurable_toml(SAMPLE_CONFIG, &candidate_matching_sample()).unwrap();
	let reparsed = merge_reconfigurable_toml(&merged, &candidate_matching_sample()).unwrap();
	assert_eq!(merged, reparsed);
}
