# Installation

Packages, archives, and a `SHA256SUMS` checksum file are published on the [latest release](https://github.com/ryanpetris/softsink/releases/latest) page.

Supported platforms:

- **Linux**: x86-64.
- **Windows**: Windows 10 and 11 on x86-64.
- **macOS**: macOS 13 or newer on Apple Silicon.
- **Android**: Android 10 or newer on arm64 phones and tablets with USB host (OTG) support.

## Linux

### Distribution Packages

Native packages target Linux x86-64 systems:

- **Arch Linux**: built against the Ubuntu 26.04 baseline (glibc 2.43).
- **Ubuntu 26.04 (`resolute`)**: uses the `resolute` `.deb` package.
- **Debian 13 (`trixie`)**: compiled natively on Debian 13 with Debian 13 libraries (`trixie` `.deb` package).

Install on Arch Linux:

```sh
sudo pacman -U softsink-*-x86_64.pkg.tar.zst
```

Install on Ubuntu 26.04 (substitute `trixie` for Debian 13):

```sh
sudo apt install ./softsink_*resolute_amd64.deb
```

Distribution packages install `softsink` on your `PATH`, add an application menu entry and icons, install documentation and third-party notices, and pull in runtime library dependencies. To upgrade, download the newer package and run the same command; saved settings are preserved.

### Portable Tar Archive

`softsink-<version>-linux-amd64.tar.gz` contains the `softsink` executable (Ubuntu 26.04 glibc 2.43 baseline), desktop entry, icons, documentation, checksums, and third-party notices.

Extract the archive, ensure the [runtime requirements](#runtime-requirements) are installed on your distribution, and run `./softsink` from the extracted directory.

### Runtime Requirements

Softsink on Linux requires:

- **Graphics and Wayland**: The Vulkan loader and a Vulkan driver whose Wayland surface supports mailbox presentation, opaque and pre-multiplied composite alpha, and `Bgra8Unorm` or `Rgba8Unorm`.
- **Client libraries**: Wayland (`libwayland-client`), `libxkbcommon`, PipeWire (`libpipewire-0.3`), and ALSA (`libasound`).
- **Audio passthrough**: A running PipeWire server with its ALSA plugin (`pipewire-audio` on Arch Linux) and WirePlumber to expose ALSA devices. This applies to both distribution packages and the portable archive.

### Launching

Open **Softsink** from your application menu or run `softsink` from a terminal. The only command-line option is `--version`, which prints the build version.

## Windows

Download `softsink-<version>-windows-amd64.zip` from the latest release, extract it, and run `softsink.exe`. Running `softsink --version` from a terminal prints the build version.

`softsink.exe` is unsigned, so the first launch can show a SmartScreen "Windows protected your PC" prompt. Choose **More info**, then **Run anyway**.

Requirements and permissions:

- **Graphics**: A GPU driver with Vulkan or DirectX 12 that supports mailbox presentation. Softsink automatically selects a compatible driver.
- **Windows N editions**: Install the Media Feature Pack for camera capture.
- **Camera and microphone access**: If no video appears, open **Settings > Privacy & security > Camera** on Windows 11 (or **Settings > Privacy > Camera** on Windows 10) and allow desktop apps to access the camera. Check **Settings > Privacy & security > Microphone** on Windows 11 (or **Settings > Privacy > Microphone** on Windows 10) for audio. Audio pairs automatically with the capture card's own audio input.

## macOS

Download `softsink-<version>-macos-arm64.zip` from the latest release, unzip it, and move `Softsink.app` to `Applications`.

The app is ad-hoc signed and not notarized, so macOS blocks the first launch. After attempting to open it, open **System Settings > Privacy & Security** and choose **Open Anyway**, or remove the quarantine attribute from a terminal:

```sh
xattr -dr com.apple.quarantine /Applications/Softsink.app
```

macOS asks for camera and microphone access on first use. If either permission is denied, there is no video or no audio; turn access back on under **System Settings > Privacy & Security > Camera** or **Microphone**.

## Android

Download `softsink-<version>-android-arm64.apk` from the latest release. The release APK is unsigned, so sign it with your own key using `apksigner` (from the Android SDK build-tools) before installing.

Create a keystore once with `keytool` (from a JDK) if you do not already have one:

```sh
keytool -genkeypair -v -keystore my-release.jks -alias softsink -keyalg RSA -keysize 2048 -validity 10000
```

Sign and verify the APK (replace `1.2.3` with the release version):

```sh
VERSION=1.2.3
apksigner sign --ks my-release.jks --out softsink-signed.apk "softsink-$VERSION-android-arm64.apk"
apksigner verify softsink-signed.apk
```

Install the signed APK with `adb install -r softsink-signed.apk` or by opening the file on the device. Sign future updates with the same key.

Connecting and permissions:

- **USB OTG**: Connect the capture card through a USB OTG adapter or hub. Android offers to open Softsink when a capture card is plugged in.
- **Permissions**: Softsink asks for camera access (`CAMERA`, which Android requires before granting USB access to video devices) and USB access to the card. Both video and audio are read over that USB access, without requesting microphone access.
- **Graphics**: Requires Vulkan with mailbox presentation.
- **Android 10**: Some unpatched Android 10 devices cannot grant USB access to video devices to apps at all. This is an Android 10 platform limitation.

See [Using Softsink](usage.md) for controls, capture modes, scaling, audio passthrough, and the stats overlay.
