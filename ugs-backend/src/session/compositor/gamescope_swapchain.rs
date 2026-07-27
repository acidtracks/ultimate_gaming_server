//! Swapchain protocol support for HDR passthrough.
//!
//! Implements both the `gamescope_swapchain_factory_v2` / `gamescope_swapchain`
//! protocol (for DXVK compatibility) and the `ugs_swapchain_factory_v2` /
//! `ugs_swapchain` protocol (for the native ugs-wsi Vulkan layer).
//!
//! The WSI Vulkan layer uses this private protocol to communicate swapchain
//! metadata (color space, HDR info) to the compositor.  By implementing it
//! here, games using the WSI layer can declare HDR content directly to
//! Ultimate Gaming Server.

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::session::compositor::color_management::{Primaries, TransferFunction};
use crate::session::compositor::protocols::gamescope_swapchain::GamescopeSwapchain;
use crate::session::compositor::protocols::gamescope_swapchain_factory_v2::GamescopeSwapchainFactoryV2;
use crate::session::compositor::protocols::ugs_swapchain::UgsSwapchain;
use crate::session::compositor::protocols::ugs_swapchain_factory_v2::UgsSwapchainFactoryV2;
use crate::session::compositor::state::UgsCompositor;

// ---------------------------------------------------------------------------
// User data
// ---------------------------------------------------------------------------

/// User data for swapchain factory globals (shared by gamescope and ugs).
pub(crate) struct SwapchainFactoryData;

/// User data for swapchain objects (shared by gamescope and ugs).
pub(crate) struct SwapchainData {
	pub surface: WlSurface,
}

// ---------------------------------------------------------------------------
// Shared handler logic
// ---------------------------------------------------------------------------

/// Common swapchain feedback handling.
fn handle_swapchain_feedback(
	state: &mut UgsCompositor,
	surface: &WlSurface,
	vk_colorspace: u32,
	vk_format: u32,
) -> (u32, u32) {
	tracing::debug!(vk_colorspace, vk_format, "swapchain_feedback");

	// Set HDR mode based on swapchain color space.  When the swapchain uses
	// HDR10_ST2084 (1000104008), the game is outputting PQ-encoded data.
	// When it switches back to sRGB (0), clear HDR state.
	// Some games (e.g. Monster Hunter Wilds) never call vkSetHdrMetadataEXT
	// and rely solely on the swapchain color space to signal HDR.
	const VK_COLOR_SPACE_SRGB_NONLINEAR: u32 = 0;
	const VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT: u32 = 1000104002;
	const VK_COLOR_SPACE_HDR10_ST2084_EXT: u32 = 1000104008;
	const VK_COLOR_SPACE_EXTENDED_SRGB_NONLINEAR_EXT: u32 = 1000104014;

	if let Some(cm) = &mut state.color_management {
		match vk_colorspace {
			// HDR10: the game submits BT.2020 + PQ data directly.
			// `set_gamescope_colorspace` preserves mastering metadata from a
			// prior `vkSetHdrMetadataEXT`.
			VK_COLOR_SPACE_HDR10_ST2084_EXT => {
				tracing::info!("swapchain_feedback: HDR10_ST2084 detected, activating HDR");
				cm.set_gamescope_colorspace(surface, TransferFunction::St2084Pq, Primaries::Bt2020);
			},
			// scRGB (extended sRGB, fp16): used by DXGI HDR games such as Control.
			// The buffers arriving via gamescope swapchain feedback are linear
			// BT.709 with values > 1.0 for HDR highlights. Tag them as scRGB-linear
			// so the encoder applies the BT.709→BT.2020 gamut mapping + PQ OETF
			// instead of treating them as already-encoded BT.2020+PQ (which
			// over-saturates and crushes highlights).
			VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT | VK_COLOR_SPACE_EXTENDED_SRGB_NONLINEAR_EXT => {
				tracing::info!("swapchain_feedback: extended sRGB (scRGB) detected, activating HDR");
				cm.set_gamescope_colorspace(surface, TransferFunction::ScrgbLinear, Primaries::Srgb);
			},
			VK_COLOR_SPACE_SRGB_NONLINEAR => {
				cm.clear_gamescope_current(surface);
			},
			_ => {},
		}
	}

	// Compute the refresh cycle to return to the WSI layer.
	let refresh_ns = state
		.output
		.preferred_mode()
		.map(|m| 1_000_000_000_000u64 / m.refresh.max(1) as u64)
		.unwrap_or(11_111_111); // ~90 fps default
	let refresh_hi = (refresh_ns >> 32) as u32;
	let refresh_lo = (refresh_ns & 0xffff_ffff) as u32;
	tracing::debug!(refresh_ns, "sending refresh_cycle");
	(refresh_hi, refresh_lo)
}

/// Common override_window_content handling.
fn handle_override_window_content(state: &mut UgsCompositor, surface: &WlSurface, x11_window: u32) {
	tracing::debug!(x11_window, "override_window_content");
	state.override_window_surface(x11_window, surface.clone());
}

/// Common set_hdr_metadata handling.
#[allow(clippy::too_many_arguments)]
fn handle_set_hdr_metadata(
	state: &mut UgsCompositor,
	surface: &WlSurface,
	display_primary_red_x: u32,
	display_primary_red_y: u32,
	display_primary_green_x: u32,
	display_primary_green_y: u32,
	display_primary_blue_x: u32,
	display_primary_blue_y: u32,
	white_point_x: u32,
	white_point_y: u32,
	max_display_mastering_luminance: u32,
	min_display_mastering_luminance: u32,
	max_cll: u32,
	max_fall: u32,
) {
	tracing::debug!(
		max_cll,
		max_fall,
		max_display_mastering_luminance,
		min_display_mastering_luminance,
		"set_hdr_metadata"
	);

	// `vkSetHdrMetadataEXT` carries only mastering metadata; the transfer
	// function comes from the swapchain color space. Update just the metadata,
	// preserving a colorspace already established by `swapchain_feedback` —
	// e.g. Cyberpunk sets HDR metadata *after* its scRGB swapchain is created,
	// and overwriting the description here would mislabel the linear scRGB
	// buffers as PQ-encoded. When no colorspace was declared yet this defaults
	// to BT.2020+PQ: the WSI layer remaps HDR→sRGB for the ICD, but DXVK
	// doesn't see the remap and performs sRGB→PQ conversion in its swapchain
	// blitter, so the pixel data arriving at the compositor is PQ-encoded.
	if let Some(cm) = &mut state.color_management {
		cm.set_gamescope_hdr_metadata(
			surface,
			max_cll,
			max_fall,
			// max is in 1 cd/m², min is in 0.0001 cd/m²; normalize both to 0.0001 cd/m² units.
			(
				min_display_mastering_luminance,
				max_display_mastering_luminance.saturating_mul(10000),
			),
			[
				(display_primary_red_x, display_primary_red_y),
				(display_primary_green_x, display_primary_green_y),
				(display_primary_blue_x, display_primary_blue_y),
			],
			(white_point_x, white_point_y),
		);
	}
}

// ===========================================================================
// gamescope_swapchain_factory_v2 — Global + Dispatch
// ===========================================================================

impl GlobalDispatch<GamescopeSwapchainFactoryV2, ()> for UgsCompositor {
	fn bind(
		_state: &mut Self,
		_handle: &DisplayHandle,
		_client: &Client,
		resource: New<GamescopeSwapchainFactoryV2>,
		_global_data: &(),
		data_init: &mut DataInit<'_, Self>,
	) {
		tracing::debug!("gamescope_swapchain_factory_v2 bound");
		data_init.init(resource, SwapchainFactoryData);
	}
}

// ---------------------------------------------------------------------------
// gamescope_swapchain_factory_v2 — Dispatch
// ---------------------------------------------------------------------------

impl Dispatch<GamescopeSwapchainFactoryV2, SwapchainFactoryData> for UgsCompositor {
	fn request(
		state: &mut Self,
		_client: &Client,
		_resource: &GamescopeSwapchainFactoryV2,
		request: <GamescopeSwapchainFactoryV2 as Resource>::Request,
		_data: &SwapchainFactoryData,
		_dhandle: &DisplayHandle,
		data_init: &mut DataInit<'_, Self>,
	) {
		use crate::session::compositor::protocols::gamescope_swapchain_factory_v2::Request;
		match request {
			Request::CreateSwapchain { surface, callback } => {
				tracing::debug!("gamescope_swapchain_factory_v2::create_swapchain");
				if let Some(cm) = &mut state.color_management {
					cm.clear_gamescope_current(&surface);
				}
				data_init.init(callback, SwapchainData { surface });
			},
			Request::Destroy => {},
		}
	}
}

// ---------------------------------------------------------------------------
// gamescope_swapchain — Dispatch
// ---------------------------------------------------------------------------

/// Shared match arms for gamescope and ugs swapchain dispatch.
///
/// Both protocols have identical request variants; only the Rust enum path
/// and the override-window-content field name differ.
macro_rules! dispatch_swapchain {
	($state:expr, $resource:expr, $data:expr, $request:expr,
	 $mod:path, $xwayland_field:ident) => {{
		use $mod as req_mod;
		match $request {
			req_mod::Request::SwapchainFeedback {
				vk_colorspace,
				vk_format,
				..
			} => {
				let (hi, lo) = handle_swapchain_feedback($state, &$data.surface, vk_colorspace, vk_format);
				$resource.refresh_cycle(hi, lo);
			},
			req_mod::Request::OverrideWindowContent {
				$xwayland_field: _,
				x11_window,
			} => {
				handle_override_window_content($state, &$data.surface, x11_window);
			},
			req_mod::Request::SetHdrMetadata {
				display_primary_red_x,
				display_primary_red_y,
				display_primary_green_x,
				display_primary_green_y,
				display_primary_blue_x,
				display_primary_blue_y,
				white_point_x,
				white_point_y,
				max_display_mastering_luminance,
				min_display_mastering_luminance,
				max_cll,
				max_fall,
			} => {
				handle_set_hdr_metadata(
					$state,
					&$data.surface,
					display_primary_red_x,
					display_primary_red_y,
					display_primary_green_x,
					display_primary_green_y,
					display_primary_blue_x,
					display_primary_blue_y,
					white_point_x,
					white_point_y,
					max_display_mastering_luminance,
					min_display_mastering_luminance,
					max_cll,
					max_fall,
				);
			},
			req_mod::Request::SetPresentMode { .. }
			| req_mod::Request::SetPresentTime { .. }
			| req_mod::Request::Destroy => {},
		}
	}};
}

impl Dispatch<GamescopeSwapchain, SwapchainData> for UgsCompositor {
	fn request(
		state: &mut Self,
		_client: &Client,
		resource: &GamescopeSwapchain,
		request: <GamescopeSwapchain as Resource>::Request,
		data: &SwapchainData,
		_dhandle: &DisplayHandle,
		_data_init: &mut DataInit<'_, Self>,
	) {
		dispatch_swapchain!(
			state,
			resource,
			data,
			request,
			super::protocols::gamescope_swapchain,
			gamescope_xwayland_server_id
		);
	}
}

// ===========================================================================
// ugs_swapchain_factory_v2 — Global + Dispatch
// ===========================================================================

impl GlobalDispatch<UgsSwapchainFactoryV2, ()> for UgsCompositor {
	fn bind(
		_state: &mut Self,
		_handle: &DisplayHandle,
		_client: &Client,
		resource: New<UgsSwapchainFactoryV2>,
		_global_data: &(),
		data_init: &mut DataInit<'_, Self>,
	) {
		tracing::debug!("ugs_swapchain_factory_v2 bound");
		data_init.init(resource, SwapchainFactoryData);
	}
}

impl Dispatch<UgsSwapchainFactoryV2, SwapchainFactoryData> for UgsCompositor {
	fn request(
		state: &mut Self,
		_client: &Client,
		_resource: &UgsSwapchainFactoryV2,
		request: <UgsSwapchainFactoryV2 as Resource>::Request,
		_data: &SwapchainFactoryData,
		_dhandle: &DisplayHandle,
		data_init: &mut DataInit<'_, Self>,
	) {
		use crate::session::compositor::protocols::ugs_swapchain_factory_v2::Request;
		match request {
			Request::CreateSwapchain { surface, callback } => {
				tracing::debug!("ugs_swapchain_factory_v2::create_swapchain");
				if let Some(cm) = &mut state.color_management {
					cm.clear_gamescope_current(&surface);
				}
				data_init.init(callback, SwapchainData { surface });
			},
			Request::Destroy => {},
		}
	}
}

// ---------------------------------------------------------------------------
// ugs_swapchain — Dispatch
// ---------------------------------------------------------------------------

impl Dispatch<UgsSwapchain, SwapchainData> for UgsCompositor {
	fn request(
		state: &mut Self,
		_client: &Client,
		resource: &UgsSwapchain,
		request: <UgsSwapchain as Resource>::Request,
		data: &SwapchainData,
		_dhandle: &DisplayHandle,
		_data_init: &mut DataInit<'_, Self>,
	) {
		dispatch_swapchain!(
			state,
			resource,
			data,
			request,
			super::protocols::ugs_swapchain,
			xwayland_server_id
		);
	}
}

// ---------------------------------------------------------------------------
// Global registration
// ---------------------------------------------------------------------------

/// Registers the ugs swapchain factory global.
///
/// Always called, even for SDR sessions — the protocol is needed for XWayland
/// bypass, refresh_cycle, and retire handling regardless of HDR support.
pub(crate) fn register_ugs_globals(display: &DisplayHandle) {
	display.create_global::<UgsCompositor, UgsSwapchainFactoryV2, _>(1, ());
}

/// Registers the gamescope swapchain factory global (DXVK HDR-compat path).
///
/// Only registered when HDR is active, because DXVK detects HDR by probing
/// this global and we must not advertise it on SDR sessions.
pub(crate) fn register_gamescope_globals(display: &DisplayHandle) {
	display.create_global::<UgsCompositor, GamescopeSwapchainFactoryV2, _>(1, ());
}
