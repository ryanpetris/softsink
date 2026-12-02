<p align="center">
  <img src="packaging/icons/app.svg" width="112" alt="Softsink logo">
</p>

<h1 align="center">Softsink</h1>

<p align="center">
  <strong>Turn your computer, phone, or tablet into a low-latency monitor.</strong>
</p>

<p align="center">
  Softsink displays live video and plays audio from UVC capture cards on Linux, Windows, macOS, and Android.
  Plug in a capture card and start viewing -- low-latency presentation, automatic audio passthrough, and controls that stay out of the way.
</p>

<p align="center">
  <a href="https://github.com/ryanpetris/softsink/releases/latest"><img src="https://img.shields.io/github/v/release/ryanpetris/softsink?label=latest" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20macOS%20%7C%20Android-informational" alt="Platform: Linux, Windows, macOS, and Android">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>

<p align="center">
  <a href="https://github.com/ryanpetris/softsink/releases/latest"><b>Download</b></a>
  &nbsp;|&nbsp;
  <a href="#quick-start">Quick Start</a>
  &nbsp;|&nbsp;
  <a href="#documentation">Documentation</a>
</p>

## Why Softsink

- **Low-latency video**: Captures MJPEG, YUYV, and NV12 from UVC capture cards and presents with minimal buffering using mailbox presentation (Vulkan on Linux and Android; Vulkan or DirectX 12 on Windows) and Metal immediate presentation on macOS.
- **Automatic audio passthrough**: Pairs the capture card's audio input automatically (directly over USB on Android) and plays it to your default output (PipeWire on Linux, WASAPI on Windows, Core Audio on macOS, and AAudio on Android), using a ~10 ms adaptive resampling buffer to absorb clock drift. Playback starts muted in Softsink on connect until you unmute.
- **Out-of-the-way controls**: Uses a compact header bar on desktop (with **Framed** and **Immersive** layouts on Linux and Windows) and auto-hiding floating controls in `F11` fullscreen and on Android.
- **Flexible scaling**: Choose **Fit**, **Fill**, **Stretch**, **Integer**, or **1:1** pixel scaling. Zoom in **Fit**, **Fill**, or **Integer**, and pan whenever **Fit**, **Fill**, **Integer**, or **1:1** crops the picture.
- **Orientation controls**: Rotate or mirror the video, and Softsink saves the orientation per capture device.
- **Live performance overlay**: Toggle **Show Stats** for presented FPS, rolling latency and frame-time graphs, an expandable Transfer/Decode/Render breakdown, and audio buffer health.
- **Plug-and-play**: Automatically picks the best capture mode, remembers per-device preferences, recovers from unplugs or stream errors, and keeps the screen awake by default while Softsink runs.

## Quick Start

### 1. Install Softsink

Download the package for your platform from the [latest release](https://github.com/ryanpetris/softsink/releases/latest):

- **Linux (x86-64)**:
  - Arch Linux: `sudo pacman -U softsink-*-x86_64.pkg.tar.zst`
  - Ubuntu 26.04 (`resolute`) or Debian 13 (substitute `trixie` for `resolute`): `sudo apt install ./softsink_*resolute_amd64.deb`
  - Other distributions: extract `softsink-<version>-linux-amd64.tar.gz` and run `./softsink`.
- **Windows (10 and 11, x86-64)**: Extract `softsink-<version>-windows-amd64.zip` and run `softsink.exe`.
- **macOS (14.2 or newer, Apple Silicon)**: Unzip `softsink-<version>-macos-arm64.zip`, move `Softsink.app` to `Applications`, and allow the ad-hoc signed app in **System Settings > Privacy & Security** on first launch.
- **Android (10 or newer, arm64 with USB OTG)**: Install `softsink-<version>-android-arm64.apk` by opening it on the device or running `adb install -r`.

See the [Installation guide](docs/installation.md) for signature verification, permissions, and platform requirements.

### 2. Connect and Launch

1. Plug in your UVC capture card (through a USB OTG adapter or hub on Android).
2. Open **Softsink** (on Android, the system also offers to open Softsink when a card is plugged in).
3. Softsink opens your last-selected (or first detected) capture card and automatically picks the fastest 16:9 mode of at least 1920x1080, then the fastest 16:10 mode of at least 1920x1200, or the fastest mode available.
4. Audio pairs automatically and starts muted in Softsink when you open or switch sources. Click the speaker mute button to unmute at the displayed level, or move the volume slider to unmute at the new level. Turn off **Mute Playback on Connect** under **Options** to use the usual source or software mute settings on future connections.

On desktop, press `F11` to toggle fullscreen, `Ctrl+C` (`Cmd+C` on macOS) to copy the current frame to the clipboard, and `Esc` to dismiss menus, the side panel, or fullscreen. On Android, tap the video to show the controls, pinch to zoom, and press **Back** to close the side panel or exit. See [Using Softsink](docs/usage.md) for controls, capture modes, scaling, audio, and the stats readout.

## Documentation

User guides:

- [Installation](docs/installation.md) -- packages, archives, permissions, and runtime requirements
- [Using Softsink](docs/usage.md) -- layouts, window controls, shortcuts, capture modes, scaling, audio, stats readout, and configuration

Developer reference:

- [Building from source](docs/building.md) -- build requirements, local builds, versioning, packaging, and repository layout

## License

Softsink is licensed under the [MIT License](LICENSE). Release packages include third-party license notices in `notices/` and `DEPENDENCIES.md`.
