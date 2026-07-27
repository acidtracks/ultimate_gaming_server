//! Input events sent from the control stream to the compositor.
//!
//! These are transport-level events that cross the tokio (network/control stream)
//! → calloop (compositor) boundary, and now also the `ugs-stream` → `ugs-compositor`
//! crate boundary. They carry only primitive data (keycodes, coordinates, button
//! codes) so they can be `Send` without any Wayland object references and without
//! either crate depending on the other.

#[derive(Debug)]
pub enum CompositorInputEvent {
	/// A key was pressed. `keycode` is a Linux evdev keycode.
	KeyDown { keycode: u32 },
	/// A key was released. `keycode` is a Linux evdev keycode.
	KeyUp { keycode: u32 },
	/// Absolute pointer motion. Coordinates are in pixels relative to the
	/// Moonlight client's screen dimensions.
	MouseMoveAbsolute {
		x: i16,
		y: i16,
		screen_width: i16,
		screen_height: i16,
	},
	/// Relative pointer motion in pixels.
	MouseMoveRelative { dx: i16, dy: i16 },
	/// A mouse button was pressed. `button` is a Linux button code (e.g. BTN_LEFT = 0x110).
	MouseButtonDown { button: u32 },
	/// A mouse button was released.
	MouseButtonUp { button: u32 },
	/// Vertical scroll. Positive = scroll up, negative = scroll down.
	ScrollVertical { amount: i16 },
	/// Horizontal scroll.
	ScrollHorizontal { amount: i16 },
}
