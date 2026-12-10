# Building Softsink from Source

This guide explains how to compile Softsink from source and build release packages for Linux, Windows, macOS, and Android.

## Contents

- [Linux](#linux)
- [Windows](#windows)
- [macOS](#macos)
- [Android](#android)
- [Build Versioning](#build-versioning)
- [Building Linux Packages with Containers](#building-linux-packages-with-containers)

## Linux

### Prerequisites

- **Rust** 1.95 or newer (official releases use Rust 1.99.1 via `rustup`).
- A C compiler, `make`, `pkg-config`, `cmake`, and `nasm`.
  - By default, Softsink builds and statically links a bundled `libjpeg-turbo`. Set `TURBOJPEG_SOURCE=pkg-config` to link a system `libjpeg-turbo` 3.0 or newer instead (which removes the `cmake` and `nasm` requirements).
- `libclang` and Linux kernel headers (`linux/videodev2.h`).
- PipeWire and ALSA development libraries.
- Python 3 for the packaging tests.

**Debian and Ubuntu:**

```sh
sudo apt-get install build-essential cmake libasound2-dev libclang-dev \
  libpipewire-0.3-dev linux-libc-dev nasm pkg-config python3
```

**Arch Linux:**

```sh
sudo pacman -S base-devel clang cmake nasm pkgconf libpipewire alsa-lib python
```

### Build and Run

From the repository root:

```sh
cargo run --release
```

To build a release executable or run the test suite:

```sh
cargo build --locked --release
cargo test --locked
python3 -m unittest discover -s tools
```

## Windows

Build on a Windows x86-64 machine.

### Prerequisites

- Visual Studio Build Tools with the MSVC toolset and Windows SDK.
- CMake, NASM, and Python 3.
- Rust with the `x86_64-pc-windows-msvc` target (official releases use Rust 1.99.1).

### Build and Package

Run `cargo run --release` to build and launch directly, or build and verify a release archive (`build/release/softsink-<version>-windows-amd64.zip`) from PowerShell:

```powershell
$version = if ($env:SOFTSINK_VERSION) { $env:SOFTSINK_VERSION } else { "0.0.0" }
cargo build --locked --release --target x86_64-pc-windows-msvc
python -X utf8 tools/package_windows.py target/x86_64-pc-windows-msvc/release/softsink.exe build/release
python -X utf8 tools/check_release_archive.py "build/release/softsink-${version}-windows-amd64.zip" $version
```

## macOS

Build on an Apple Silicon Mac.

### Prerequisites

- Xcode Command Line Tools, CMake, and Python 3.
- Rust with the `aarch64-apple-darwin` target (official releases use Rust 1.99.1).

### Build and Package

Build the release binary, package `Softsink.app` into `build/release/softsink-<version>-macos-arm64.zip`, and verify the archive:

```sh
MACOSX_DEPLOYMENT_TARGET=14.2 cargo build --locked --release --target aarch64-apple-darwin
python3 tools/package_macos.py target/aarch64-apple-darwin/release/softsink build/release
python3 tools/check_release_archive.py "build/release/softsink-${SOFTSINK_VERSION:-0.0.0}-macos-arm64.zip" "${SOFTSINK_VERSION:-0.0.0}"
```

You can also run `cargo run --release` without bundling; macOS then attributes camera and microphone permissions to your terminal app.

## Android

Android APKs are built on Linux.

### Prerequisites

- JDK 17 or newer.
- Python 3 and CMake.
- Android SDK with `ANDROID_HOME` set and the following packages installed via `sdkmanager`:
  - `platforms;android-36`
  - `build-tools;36.0.0`
  - `ndk;30.0.16248370`

  *(Gradle selects NDK `30.0.16248370` automatically from `ANDROID_HOME`. `ANDROID_NDK_HOME` is only needed if you run `tools/package_android.py native` directly.)*
- Rust with the `aarch64-linux-android` target (official releases use Rust 1.99.1) and `cargo-ndk` 4.1.2:

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
```

### Debug APK (Quick Testing)

To build a debug-signed APK (`build/release/softsink-<version>-android-arm64-debug.apk`) ready for `adb install` without creating a keystore:

```sh
python3 tools/package_android.py debug
```

### Release APK

Build and verify the unsigned release APK (`build/release/softsink-<version>-android-arm64.apk`):

```sh
python3 tools/package_android.py release
python3 tools/check_release_archive.py "build/release/softsink-${SOFTSINK_VERSION:-0.0.0}-android-arm64.apk" "${SOFTSINK_VERSION:-0.0.0}"
```

Android requires release APKs to be signed before installation. Create a keystore once with `keytool` if you don't already have one, then sign and verify with `apksigner` (from `$ANDROID_HOME/build-tools/36.0.0/`):

```sh
keytool -genkeypair -v -keystore my-release.jks -alias softsink -keyalg RSA -keysize 2048 -validity 10000
apksigner sign --ks my-release.jks --out build/release/softsink-signed.apk \
  "build/release/softsink-${SOFTSINK_VERSION:-0.0.0}-android-arm64.apk"
apksigner verify build/release/softsink-signed.apk
```

## Build Versioning

Source manifests default to version `0.0.0`. Set `SOFTSINK_VERSION` to `MAJOR.MINOR.PATCH` (no `v` prefix or leading zeroes) to embed a version into the executable and packages.

Optional environment variables:

- `SOURCE_DATE_EPOCH`: Unix timestamp in seconds for reproducible package timestamps.
- `SOFTSINK_HOMEPAGE`: Package homepage URL override (defaults to `https://github.com/ryanpetris/softsink`).

For Android builds, `versionCode` is calculated from `SOFTSINK_VERSION` as `MAJOR * 1,000,000 + MINOR * 1,000 + PATCH` (for example, `0.3.4` becomes `3004`, and `0.0.0` uses `1`). `MINOR` and `PATCH` may each be up to `999`, and `versionCode` cannot exceed `2,100,000,000`.

## Building Linux Packages with Containers

Linux x86-64 release packages can be built and verified inside clean containers, writing finished artifacts to `build/release/`.

### Prerequisites

- Bash, Python 3, and `just`
- [Docker](https://docs.docker.com/engine/install/) (or Podman by setting `DOCKER=podman`)

**Debian and Ubuntu:**

```sh
sudo apt-get install just python3
```

**Arch Linux:**

```sh
sudo pacman -S just python
```

### Packaging Recipes

Run all recipes from the repository root (run `just` with no arguments to list available recipes):

```sh
export SOFTSINK_VERSION=1.2.3
just check-package-host-tar
export HOST_ARCHIVE="build/release/softsink-$SOFTSINK_VERSION-linux-amd64.tar.gz"
just check-package-arch
just DEB_DISTRIBUTION=resolute check-package-deb
unset HOST_ARCHIVE
just DEB_DISTRIBUTION=trixie check-package-deb
```

To build packages without running the verification containers, use `package-host-tar`, `package-host-arch`, and `package-host-deb`.

Available Linux targets:

- **Portable tar archive** (`package-host-tar`): Builds on Ubuntu 26.04 (glibc 2.43) and produces `build/release/softsink-<version>-linux-amd64.tar.gz`, containing the executable, desktop entry, icons, documentation, checksums, and third-party notices.
- **Arch Linux** (`package-host-arch`): Repackages the portable archive into `build/release/softsink-<version>-1-x86_64.pkg.tar.zst`. Accepts `HOST_ARCHIVE`.
- **Ubuntu 26.04** (`DEB_DISTRIBUTION=resolute package-host-deb`): Repackages the portable archive into `build/release/softsink_<version>-1.resolute_amd64.deb`. Accepts `HOST_ARCHIVE`.
- **Debian 13** (`DEB_DISTRIBUTION=trixie package-host-deb`): Compiles against Debian 13 libraries into `build/release/softsink_<version>-1.trixie_amd64.deb`. Does not accept `HOST_ARCHIVE`.

### What Package Verification Checks

Each `check-package-*` recipe installs or extracts the built artifact in a fresh disposable container and verifies:

- Complete file list, file permissions, and desktop entry metadata.
- Third-party dependency inventory (`dependencies.json`), bundled notices, and SHA-256 hashes.
- Expected Linux x86-64 binary linkage and loadable runtime libraries.
- `softsink --version` output matching `SOFTSINK_VERSION`.
- Clean uninstall with no leftover packaged files.
