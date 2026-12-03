<p align="center">
  <img src="packaging/icons/app.svg" width="112" alt="Softsink logo">
</p>

<h1 align="center">Softsink</h1>

<p align="center">
  <strong>Turn your computer, phone, or tablet into a low-latency monitor.</strong>
</p>

<p align="center">
  Softsink is a lightweight, plug-and-play viewer for USB (UVC) capture cards on Linux, Windows, macOS, and Android.
  Plug in a game console, camera, Raspberry Pi, or headless PC and start viewing right away—with crisp video, automatic audio, and controls that stay out of your way.
</p>

<p align="center">
  <a href="https://github.com/ryanpetris/softsink/releases/latest"><img src="https://img.shields.io/github/v/release/ryanpetris/softsink?label=latest" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20macOS%20%7C%20Android-informational" alt="Platform: Linux, Windows, macOS, and Android">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>

<p align="center">
  <a href="https://github.com/ryanpetris/softsink/releases/latest"><b>Download</b></a>
  &nbsp;|&nbsp;
  <a href="#installation">Installation</a>
  &nbsp;|&nbsp;
  <a href="#quick-start">Quick Start</a>
  &nbsp;|&nbsp;
  <a href="#documentation">Documentation</a>
</p>

## Why Softsink?

Most capture apps are built for recording and streaming—full of scenes, timelines, and extra latency. Softsink is built for one thing: **using your screen as a fast, reliable display** for anything plugged into a USB capture card.

- **Built for low latency**: Displays MJPEG, YUYV, and NV12 video with minimal buffering for responsive, real-time viewing and gameplay.
- **Automatic audio passthrough**: Pairs automatically with your capture card's audio and keeps it in sync. Audio starts safely muted when you connect until you're ready to unmute.
- **Controls that stay out of the way**: Use the compact header bar when you want quick access, or switch to edge-to-edge **Immersive** and fullscreen modes with auto-hiding controls.
- **Flexible scaling, zoom, and pan**: Choose **Fit**, **Fill**, **Stretch**, pixel-sharp **Integer**, or **1:1** scaling, and zoom or pan whenever you want a closer look.
- **Rotate and mirror**: Rotate in 90° steps or flip horizontally and vertically—remembered automatically for each capture card.
- **One-click frame capture**: Copy a full-resolution frame straight to your clipboard without UI overlays or black bars.
- **Plug-and-play reliability**: Automatically picks the best resolution and frame rate, remembers your per-device preferences, recovers smoothly if a cable is unplugged, and keeps your screen awake while you watch.
- **Optional live stats**: Toggle a compact performance overlay to check FPS, latency, frame pacing, and audio buffer health.

## Installation

Download the latest package for your platform from the [Releases page](https://github.com/ryanpetris/softsink/releases/latest):

- **Linux (x86-64)**:
  - **Arch Linux**: `sudo pacman -U softsink-*-x86_64.pkg.tar.zst`
  - **Ubuntu 26.04**: `sudo apt install ./softsink_*resolute_amd64.deb`
  - **Debian 13**: `sudo apt install ./softsink_*trixie_amd64.deb`
  - **Other distributions**: Extract `softsink-<version>-linux-amd64.tar.gz` and run `./softsink`.
- **Windows (10 & 11, x86-64)**: Extract `softsink-<version>-windows-amd64.zip` and run `softsink.exe`.
- **macOS (14.2+, Apple Silicon)**: Unzip `softsink-<version>-macos-arm64.zip`, drag `Softsink.app` into **Applications**, and allow it in **System Settings > Privacy & Security** on first launch.
- **Android (10+, arm64 with USB OTG)**: Open `softsink-<version>-android-arm64.apk` on your device to install it, or run `adb install -r softsink-<version>-android-arm64.apk`.

See the [Installation Guide](docs/installation.md) for system requirements, permissions, and download verification.

## Quick Start

1. **Plug in your capture card** (use a USB OTG adapter or hub on Android).
2. **Launch Softsink**—on Android, your device will also offer to open Softsink automatically when a card is connected.
3. **Start viewing**: Softsink automatically opens your capture card at its best available resolution and frame rate.
4. **Unmute audio**: Audio starts muted on connect to prevent unexpected loud sound. Click the speaker button or move the volume slider to hear audio.

### Everyday Controls

| Action | Linux & Windows | macOS | Android |
| --- | --- | --- | --- |
| Show / hide controls | Header bar, or move mouse in Immersive / fullscreen | Header bar, or move mouse in fullscreen | Tap the video |
| Toggle fullscreen | `F11` | `F11` | Always fullscreen |
| Copy frame to clipboard | `Ctrl+C` | `Cmd+C` | Copy button (or `Ctrl+C`) |
| Zoom in / out / reset | Scroll wheel, `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Scroll wheel, `Cmd++` / `Cmd+-` / `Cmd+0` | Pinch to zoom |
| Pan zoomed video | Click and drag | Click and drag | Drag with one finger |
| Close menus / panel / fullscreen | `Esc` | `Esc` | **Back** |

For full details on layouts, capture modes, scaling, audio controls, stats, and settings, see [Using Softsink](docs/usage.md).

## Documentation

- [Installation Guide](docs/installation.md) — Supported platforms, packages, permissions, and download verification
- [Using Softsink](docs/usage.md) — Sources, capture modes, layouts, scaling, audio, stats overlay, shortcuts, and settings
- [Building from Source](docs/building.md) — Compiling Softsink and building packages yourself

## License

Softsink is licensed under the [MIT License](LICENSE). Release packages include third-party license notices in `notices/` and `DEPENDENCIES.md`.
