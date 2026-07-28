# Ultimate Gaming Server 🎮

Ultimate Gaming Server lets you stream games from your PC to any device running [Moonlight](https://moonlight-stream.org/).
Your keyboard, mouse, and controller inputs are sent back to the host so you can play games remotely as if you were sitting in front of it.

## Features

- **Isolated streaming sessions**: Each stream runs in its own compositor, completely separate from your desktop environment. Your host PC can still be used for other things while you stream.
- **No monitor required**: Works on headless servers — no HDMI dummy plug needed.
- **Hardware video encoding**: H.264, H.265, and AV1 encoding using the GPU.

> ⚠️ **AV1 Warning**: AV1 encoding is experimental and has issues on NVIDIA GPUs that cause frame sizes to grow over time ([see issue](https://github.com/nvpro-samples/vk_video_samples/issues/217)). This should be fixed in driver version 595.44.3.0. Until then, stick with H.264 or H.265.
- **HDR support**: True 10-bit HDR streaming for supported games.
- **Full input support**: Mouse, keyboard, and gamepad (including motion, touchpad, and haptics).
- **Audio streaming**: Stereo and surround sound (5.1/7.1) with low-latency Opus encoding.

## Requirements

1. **Linux only**. Tested on Arch Linux, but it's been reported to work on other Linux distributions too.
1. **systemd**. Required for launching and managing application processes. Almost all modern Linux distributions include it by default.
1. **A GPU with Vulkan video encoding**. NVIDIA RTX, AMD RDNA2+, or Intel Arc.
1. **Moonlight v6.0.0 or higher**. Compatibility with older versions or unofficial ports is not guaranteed.

## Architecture

Two cooperating services, communicating over D-Bus on the session bus:

- **`ugs-backend`**: the streaming engine — compositor, session state machine, video/audio/control pipelines. Owns the GPU/DRM/Wayland/Vulkan resources.
- **`ugs-frontend`**: the GameStream network API — pairing, RTSP, mDNS advertisement. Talks to `ugs-backend` as a D-Bus client, never touches the GPU directly.

## Installation

### Source

The following dependencies are required to build:

```sh
sudo pacman -S \
   clang \
   cmake \
   gcc-libs \
   glibc \
   libc++ \
   libevdev \
   libpulse \
   libxkbcommon \
   make \
   mesa \
   opus \
   pkg-config \
   rust \
   shaderc \
   vulkan-headers \
   wayland
```

Then build both services and the Vulkan capture layer:

```sh
cargo build --release
```

Install the binaries, systemd units, Vulkan layer, and udev rule (adjust paths for your distribution if not using the `dist/` files as-is):

```sh
sudo install -Dm755 target/release/ugs-backend /usr/bin/ugs-backend
sudo install -Dm755 target/release/ugs-frontend /usr/bin/ugs-frontend
sudo install -Dm755 target/release/ugs-admin /usr/bin/ugs-admin
sudo install -Dm755 dist/start-ugs.sh /usr/bin/start-ugs.sh
sudo install -Dm755 target/release/libugs_capture.so /usr/lib/ugs/vulkan-layers/libugs_capture.so
sudo install -Dm644 dist/VkLayer_ugs_capture.json /usr/share/vulkan/implicit_layer.d/VkLayer_ugs_capture.json
sudo install -Dm644 dist/ugs-backend@.service /usr/lib/systemd/system/ugs-backend@.service
sudo install -Dm644 dist/ugs-frontend@.service /usr/lib/systemd/system/ugs-frontend@.service
sudo install -Dm644 dist/ugs-admin@.service /usr/lib/systemd/system/ugs-admin@.service
sudo install -Dm644 dist/ugs-modules.conf /usr/lib/modules-load.d/ugs-modules.conf
sudo install -Dm644 dist/60-ultimate-gaming-server.rules /usr/lib/udev/rules.d/60-ultimate-gaming-server.rules
sudo systemctl daemon-reload
```

To run Ultimate Gaming Server for your user:

1. **Enable user lingering**:
   ```sh
   sudo loginctl enable-linger $USER
   ```
   This allows the backend to run applications in the user's session even when the user is not logged in.

   If your user is always logged in when you want to stream, you can skip this step.

2. **Set the admin UI's password** (one-time, before starting `ugs-admin` for the first time):
   ```sh
   ugs-admin ~/.config/ultimate-gaming-server/config.toml set-password
   ```

3. **Enable all three services to start on boot and run immediately**:
   ```sh
   sudo systemctl enable --now ugs-backend@$USER ugs-frontend@$USER ugs-admin@$USER
   ```

## Configuration

A configuration file is created automatically if the path you provide doesn't exist. It defaults to `$XDG_CONFIG_HOME/ultimate-gaming-server/config.toml` (typically `~/.config/ultimate-gaming-server/config.toml`), shared between all three services — each reads only the sections it needs.

### Web administration UI

`ugs-admin` serves a small web UI (default port `8080`, `[admin] port` in `config.toml`) for day-to-day administration without hand-editing `config.toml`: a dashboard (current session status, GPU HDR capability), game-library management (add/remove applications), and paired-device management (list/revoke individual pairings, complete a new device's pairing by entering the PIN Moonlight shows you, or bulk-clear pairings made before this tracking existed).

Set (or change) the admin password with:

```sh
ugs-admin ~/.config/ultimate-gaming-server/config.toml set-password
```

It's plain HTTP, meant for LAN-only access — there's no TLS here, so treat it like any other unencrypted LAN admin panel (don't expose the port beyond your LAN). Editing stream/compositor settings (bitrate, resolution, encoder backend) isn't in the UI yet; use `config.toml` directly for those (see below) or the `/config/preview` and `/config/confirm` HTTP endpoints (below).

### Pairing with a client

When you connect with Moonlight for the first time, it will show a PIN. Enter it in `ugs-admin`'s "Appareils appairés" page (it shows a form for any device currently waiting on a PIN), a notification that appears on the host and opens the pairing page, or manually at http://localhost:47989/pin .

You can also pair from the command line:

```sh
curl -X POST "http://localhost:47989/submit-pin" -d "uniqueid=0123456789ABCDEF&pin=<PIN>"
```

### Adding applications

Each application runs in its own isolated streaming session. Add them to `config.toml` like this:

```toml
[[application]]
title = "Steam"
boxart = "/path/to/steam.png"  # optional
command = ["/usr/bin/steam", "steam://open/bigpicture"]
```

- `title`: The name shown in Moonlight.
- `boxart` (optional): Path to a cover image.
- `command`: The command to run. First entry is the executable, the rest are arguments.
- `pre_command` (optional): Commands to run before launching the application. Each entry is a separate command, executed in order. Runs synchronously — the session waits for all to finish.
- `post_command` (optional): Commands to run after the streaming session ends. Each entry is a separate command, executed in order. Runs synchronously — the server waits for all to finish.

Example:

```toml
[[application]]
title = "Steam"
command = ["/usr/bin/steam", "steam://open/bigpicture"]
pre_command = [
    ["/usr/bin/systemctl", "stop", "conflicting.service"],
    ["/usr/bin/nvidia-smi", "pstate", "50"],
]
post_command = [
    ["/usr/bin/nvidia-smi", "pstate", "performance"],
]
```

### Application scanners

Scanners automatically detect installed applications so you don't have to add them manually.

**Steam scanner** — finds all installed Steam games:

```toml
[[application_scanner]]
type = "steam"
library = "$HOME/.local/share/Steam"
command = ["/usr/bin/steam", "-bigpicture", "steam://rungameid/{game_id}"]
```

**Desktop scanner** — finds applications from `.desktop` files:

```toml
[[application_scanner]]
type = "desktop"
directories = [
  "$HOME/.local/share/applications",
  "/usr/share/applications",
]
include_terminal = false
resolve_icons = true
```

## FAQ

1. **How does this compare to [Sunshine](https://github.com/LizardByte/Sunshine)?**
   - Sunshine supports more platforms and has more features overall. Ultimate Gaming Server is Linux-only.
   - Ultimate Gaming Server runs each streaming session in its own isolated environment, separate from your desktop. This means your host PC stays usable while you stream, and it works without an active desktop session.

## Security

Ultimate Gaming Server is **not designed for use on public networks**.
The underlying GameStream protocol has limitations that mean traffic is not fully encrypted at the application level.

If you need to stream over the internet, use a VPN such as [Tailscale](https://tailscale.com/), [WireGuard](https://www.wireguard.com/), or [ZeroTier](https://www.zerotier.com/).

**Do not expose these ports directly to the internet.**

## Acknowledgement

This wouldn't have been possible without the incredible work by the people behind the following projects:

1. [Moonlight](https://moonlight-stream.org/), without it there would be no client for this project.
2. [Sunshine](https://github.com/LizardByte/Sunshine), which laid a lot of the groundwork for the host part of the API.
3. [Inputtino](https://github.com/games-on-whales/inputtino), for a thorough implementation of input devices.
4. [magic-mirror](https://github.com/colinmarc/magic-mirror), for inspiration of using Vulkan and a Wayland compositor for headless streaming.
5. [Moonshine](https://github.com/hgaiser/moonshine), the project this one was originally forked from before diverging into its current architecture.
