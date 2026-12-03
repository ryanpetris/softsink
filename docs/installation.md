# Installation

Packages, portable archives, and a `SHA256SUMS` checksum file are available on the [Releases page](https://github.com/ryanpetris/softsink/releases/latest).

## Supported Platforms

| Platform | Architecture | Minimum Version | Download |
| --- | --- | --- | --- |
| **Linux** | x86-64 | Arch Linux, Ubuntu 26.04, Debian 13, or compatible | `.pkg.tar.zst`, `.deb`, or `.tar.gz` |
| **Windows** | x86-64 | Windows 10 or 11 | `.zip` |
| **macOS** | Apple Silicon (`arm64`) | macOS 14.2 or newer | `.zip` |
| **Android** | `arm64` | Android 10 or newer (with USB OTG) | `.apk` |

- [Linux](#linux)
- [Windows](#windows)
- [macOS](#macos)
- [Android](#android)
- [Verifying Downloads](#verifying-downloads)

## Linux

### Distribution Packages

Native packages install `softsink` on your `PATH`, add an application menu entry and icons, install documentation and third-party notices, and pull in required runtime libraries. To upgrade later, download the newer package and run the same install command—your saved settings are preserved.

- **Arch Linux** (built against glibc 2.43):

  ```sh
  sudo pacman -U softsink-*-x86_64.pkg.tar.zst
  ```

- **Ubuntu 26.04 (`resolute`)**:

  ```sh
  sudo apt install ./softsink_*resolute_amd64.deb
  ```

- **Debian 13 (`trixie`)**:

  ```sh
  sudo apt install ./softsink_*trixie_amd64.deb
  ```

### Portable Archive (Other Distributions)

`softsink-<version>-linux-amd64.tar.gz` contains the `softsink` executable (built against glibc 2.43), desktop entry, icons, documentation, checksums, and third-party notices.

Extract the archive, make sure the [system requirements](#linux-requirements) below are installed on your distribution, and launch `./softsink` from the extracted folder.

### Linux Requirements

Softsink on Linux requires:

- **Display and graphics**: A Wayland desktop with a Vulkan-capable GPU driver that supports low-latency mailbox presentation.
- **Audio passthrough**: A running PipeWire audio server with WirePlumber (and `pipewire-audio` on Arch Linux) so your capture card's audio input is available. This applies to both distribution packages and the portable archive.
- **System libraries** (for the portable archive; distribution packages install these automatically): Vulkan loader (`libvulkan`), Wayland client (`libwayland-client`), `libxkbcommon`, PipeWire (`libpipewire-0.3`), and ALSA (`libasound`).

### Launching

Open **Softsink** from your application menu or run `softsink` in a terminal. Run `softsink --version` to print the installed version.

## Windows

1. Download `softsink-<version>-windows-amd64.zip` from the [Releases page](https://github.com/ryanpetris/softsink/releases/latest) and extract it to a folder of your choice.
2. Run `softsink.exe`. You can also run `softsink --version` from a terminal to check the installed version.

Because `softsink.exe` is not code-signed, Windows SmartScreen may display a **"Windows protected your PC"** prompt on first launch. Select **More info**, then **Run anyway**.

### Windows Requirements and Permissions

- **Graphics**: A GPU driver with Vulkan or DirectX 12 support (Softsink automatically selects a compatible driver).
- **Windows N editions**: Install Microsoft's **Media Feature Pack** to enable video capture.
- **Camera and microphone access**: If no video appears, allow desktop apps to access the camera in **Settings > Privacy & security > Camera** (Windows 11) or **Settings > Privacy > Camera** (Windows 10). If there is no audio, check the matching **Microphone** privacy setting as well—Windows treats capture card audio inputs as microphones.

## macOS

1. Download `softsink-<version>-macos-arm64.zip` from the [Releases page](https://github.com/ryanpetris/softsink/releases/latest) and unzip it.
2. Move `Softsink.app` to your **Applications** folder.
3. On first launch, macOS blocks the app because it is ad-hoc signed and not notarized. After trying to open it once, go to **System Settings > Privacy & Security** and click **Open Anyway**.

Alternatively, you can clear the macOS quarantine flag from Terminal:

```sh
xattr -dr com.apple.quarantine /Applications/Softsink.app
```

### macOS Permissions

macOS asks for **Camera** and **Microphone** access the first time you use Softsink:

- If **Camera** access is denied, the window displays **Camera Access Is Off**.
- If **Microphone** access is denied, video plays without audio.

You can change these permissions at any time under **System Settings > Privacy & Security > Camera** and **Microphone**.

## Android

1. Download `softsink-<version>-android-arm64.apk` from the [Releases page](https://github.com/ryanpetris/softsink/releases/latest).
2. Open the APK on your phone or tablet to install it (allow installing from that source if Android prompts you), or install it from a computer with:

   ```sh
   adb install -r softsink-<version>-android-arm64.apk
   ```

### Connecting and Permissions

- **USB OTG**: Connect your capture card using a USB OTG adapter or USB-C hub. Android will offer to open Softsink automatically whenever you plug in a capture card.
- **Permissions**: Softsink asks for **Camera** permission (Android requires this before granting USB access to video devices) and USB access to the capture card. Both video and audio are read directly over USB—Softsink does not request microphone permission.
- **Graphics**: Requires a device with Vulkan support.
- **Android 10 note**: Some unpatched Android 10 devices have an OS limitation that prevents apps from accessing USB video devices.

### Verifying the Android APK Signature

Official release APKs are signed with Softsink's release key (`CN=Softsink`). To verify an APK before installing, run `apksigner` (from the Android SDK build-tools):

```sh
apksigner verify --print-certs softsink-<version>-android-arm64.apk
```

Confirm that the signer certificate's SHA-256 digest matches:

```text
28a14a3dcd7bc232821627c3ce3b0fd0e8e9d24a1cb55151f442fe3bebd64961
```

## Verifying Downloads

Every release includes a `SHA256SUMS` file with SHA-256 checksums for all published packages and archives. To verify a downloaded file against `SHA256SUMS`:

- **Linux**: `sha256sum --ignore-missing -c SHA256SUMS`
- **macOS**: `shasum -a 256 --ignore-missing -c SHA256SUMS`
- **Windows (PowerShell)**: Run `Get-FileHash <downloaded-file> -Algorithm SHA256` and compare the hash with the matching line in `SHA256SUMS`.

---

Ready to plug in and watch? Continue to [Using Softsink](usage.md).
