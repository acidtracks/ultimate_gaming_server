#![allow(non_upper_case_globals, non_camel_case_types)]

use smithay::reexports::wayland_server;
use wayland_server::protocol::*;

pub(crate) mod __interfaces {
	use super::wayland_server;
	use wayland_server::backend as wayland_backend;
	use wayland_server::protocol::__interfaces::*;
	wayland_scanner::generate_interfaces!("src/protocols/gamescope-swapchain.xml");
}

pub(crate) mod __ugs_interfaces {
	use super::wayland_server;
	use wayland_server::backend as wayland_backend;
	use wayland_server::protocol::__interfaces::*;
	wayland_scanner::generate_interfaces!("src/protocols/ugs-swapchain.xml");
}

use self::__interfaces::*;
wayland_scanner::generate_server_code!("src/protocols/gamescope-swapchain.xml");

use self::__ugs_interfaces::*;
wayland_scanner::generate_server_code!("src/protocols/ugs-swapchain.xml");
