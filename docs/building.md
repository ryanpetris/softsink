# Building Softsink

This guide covers building Softsink locally on Linux, Windows, macOS, and Android, versioning release builds, building and validating Linux packages in containers, and the repository layout.

## Building Locally

### Linux

Prerequisites:

- Rust 1.95 or newer (release containers use Rust 1.99.1 via `rustup`).
- A C compiler, `make`, `pkg-config`, `cmake`, and `nasm`. By default, `turbojpeg-sys` compiles and statically links a bundled `libjpeg-turbo`. Set `TURBOJPEG_SOURCE=pkg-config` to link a system `libjpeg-turbo` 3.0 or newer instead (which requires neither `cmake` nor `nasm`).
- `libclang` for generating C bindings, and Linux kernel headers providing `linux/videodev2.h`.
- PipeWire and ALSA development files.

Debian and Ubuntu:

```sh
sudo apt-get install build-essential cmake libasound2-dev libclang-dev \
  libpipewire-0.3-dev linux-libc-dev nasm pkg-config
```

Arch Linux:

```sh
sudo pacman -S base-devel clang cmake nasm pkgconf libpipewire alsa-lib
```

Build and run from the repository root:

```sh
cargo run --release
```

Build a locked release binary or run unit tests:

```sh
cargo build --locked --release
cargo test --locked
```

### Windows

Build on Windows. Prerequisites:

- Visual Studio Build Tools with the MSVC toolset and Windows SDK.
- CMake, NASM, and Python 3.
- Rust with the `x86_64-pc-windows-msvc` target (release builds use Rust 1.99.1).

Build the release executable, package it into `build/release/softsink-<version>-windows-amd64.zip`, and check the archive from PowerShell:

```powershell
$version = if ($env:SOFTSINK_VERSION) { $env:SOFTSINK_VERSION } else { "0.0.0" }
cargo build --locked --release --target x86_64-pc-windows-msvc
python -X utf8 tools/package_windows.py target/x86_64-pc-windows-msvc/release/softsink.exe build/release
python -X utf8 tools/check_release_archive.py "build/release/softsink-${version}-windows-amd64.zip" $version
```

### macOS

Build on macOS. Prerequisites:

- Xcode Command Line Tools, CMake, and Python 3.
- Rust with the `aarch64-apple-darwin` target (release builds use Rust 1.99.1).

Build the release executable, package it into `build/release/softsink-<version>-macos-arm64.zip`, and check the archive:

```sh
MACOSX_DEPLOYMENT_TARGET=14.2 cargo build --locked --release --target aarch64-apple-darwin
python3 tools/package_macos.py target/aarch64-apple-darwin/release/softsink build/release
python3 tools/check_release_archive.py "build/release/softsink-${SOFTSINK_VERSION:-0.0.0}-macos-arm64.zip" "${SOFTSINK_VERSION:-0.0.0}"
```

`cargo run --release` also works unbundled; macOS then attributes camera and microphone permissions to the terminal app.

### Android

Build on Linux. Prerequisites:

- JDK 17 or newer.
- Python 3 and CMake.
- The Android SDK with `ANDROID_HOME` set, plus platform 36, build-tools 36.0.0, and NDK `30.0.16248370` installed into the SDK with `sdkmanager` (`platforms;android-36`, `build-tools;36.0.0`, and `ndk;30.0.16248370`). Gradle selects NDK `30.0.16248370` from `ANDROID_HOME` for the packaging commands; `ANDROID_NDK_HOME` is only read when running `tools/package_android.py native` directly.
- Rust with the `aarch64-linux-android` target (release builds use Rust 1.99.1) and `cargo-ndk` 4.1.2:

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
```

Build and check the unsigned release APK (`build/release/softsink-<version>-android-arm64.apk`):

```sh
python3 tools/package_android.py release
python3 tools/check_release_archive.py "build/release/softsink-${SOFTSINK_VERSION:-0.0.0}-android-arm64.apk" "${SOFTSINK_VERSION:-0.0.0}"
```

Local release builds are unsigned (the release workflow signs published APKs in CI), so a locally built release APK must be signed with your own key before Android installs it. Create a keystore once with `keytool` if needed, then sign and verify with `apksigner` (from the Android SDK build-tools):

```sh
keytool -genkeypair -v -keystore my-release.jks -alias softsink -keyalg RSA -keysize 2048 -validity 10000
apksigner sign --ks my-release.jks --out build/release/softsink-signed.apk \
  "build/release/softsink-${SOFTSINK_VERSION:-0.0.0}-android-arm64.apk"
apksigner verify build/release/softsink-signed.apk
```

For local testing without a keystore, build a debug-signed APK (`build/release/softsink-<version>-android-arm64-debug.apk`) for `adb install`:

```sh
python3 tools/package_android.py debug
```

## Versioning

Tracked manifests use `0.0.0`. Set `SOFTSINK_VERSION` to `MAJOR.MINOR.PATCH` (no `v` prefix or leading zeroes) to stamp a release version into the binary and packages. Optional variables:

- `SOURCE_DATE_EPOCH`: Unix timestamp in seconds for deterministic package timestamps.
- `SOFTSINK_HOMEPAGE`: Package homepage URL override (defaults to `https://github.com/ryanpetris/softsink`).

Android builds compute `versionCode` from `SOFTSINK_VERSION` as `MAJOR * 1,000,000 + MINOR * 1,000 + PATCH`. For example, `0.3.4` or tag `v0.3.4` gives 3004. A local `0.0.0` build uses 1, and release tags cannot use `v0.0.0`. `MINOR` and `PATCH` each go up to 999, and `versionCode` cannot exceed 2,100,000,000.

The GitHub Actions release workflow (`.github/workflows/release.yml`) triggers on `vMAJOR.MINOR.PATCH` tags, strips the leading `v` for `SOFTSINK_VERSION`, sets `SOURCE_DATE_EPOCH` from the tagged commit, builds and checks the Linux, Windows, macOS, and Android packages, and publishes them alongside `SHA256SUMS`. Pull requests run `cargo test --locked` on Linux in `.github/workflows/test.yml`, and publishing a tagged release also requires that test job to pass.

## Packaging with Containers

Linux packaging recipes run on Linux x86-64 inside containers built from `docker/` and write artifacts to `build/release/`.

### Prerequisites

- Bash, Python 3, and `just`
- [Docker](https://docs.docker.com/engine/install/) (or Podman via `DOCKER=podman`)

Debian and Ubuntu:

```sh
sudo apt-get install just python3
```

Arch Linux:

```sh
sudo pacman -S just python
```

### Recipes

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

Use `package-host-tar`, `package-host-arch`, and `package-host-deb` to build packages without running the verification containers.

Target details:

- **Portable tar archive** (`package-host-tar`): Builds on Ubuntu 26.04 (glibc 2.43) and writes `build/release/softsink-<version>-linux-amd64.tar.gz`, including the binary, desktop entry, icons, docs, checksums, and generated third-party notices.
- **Arch Linux** (`package-host-arch`): Repackages the portable archive into `build/release/softsink-<version>-1-x86_64.pkg.tar.zst`. Accepts `HOST_ARCHIVE`.
- **Ubuntu 26.04** (`DEB_DISTRIBUTION=resolute package-host-deb`): Repackages the portable archive into `build/release/softsink_<version>-1.resolute_amd64.deb`. Accepts `HOST_ARCHIVE`.
- **Debian 13** (`DEB_DISTRIBUTION=trixie package-host-deb`): Compiles its own executable against Debian 13 libraries into `build/release/softsink_<version>-1.trixie_amd64.deb` and rejects `HOST_ARCHIVE`.

### Package Validation

Each `check-package-*` recipe installs or extracts the built artifact in a fresh disposable runtime container without a GPU or display and verifies:

- Exact file set, permissions, and desktop entry metadata.
- Dependency inventory (`dependencies.json`), all bundled component and crate notices, and every notice's SHA-256 hash.
- Linux x86-64 ELF target, expected dynamic library linkage (no missing libraries and no dynamic `libturbojpeg`), and loadable runtime shared libraries.
- `softsink --version` output matching `SOFTSINK_VERSION`.
- Clean removal leaving no packaged files behind.

## Repository Layout

- `src/`: Rust application source and WGSL shaders. Platform-specific code lives in `src/platform/linux/`, `src/platform/windows/`, `src/platform/macos/`, and `src/platform/android/`. On Android, the userspace UVC driver is in `src/uvc/`, and USB Audio Class descriptor parsing and PCM conversion are in `src/uac.rs`.
- `android/`: Android Gradle project, manifest, `SoftsinkActivity`, and `FrameProvider`.
- `assets/`: Bundled Inter and Phosphor Icons fonts and their license texts.
- `docs/`: Installation, usage, and build documentation.
- `docker/`: Dockerfiles for Linux host builds and packaging, plus the `just` installer used by the release workflow.
- `packaging/`: Arch (`PKGBUILD`), Debian/Ubuntu packaging files, desktop entry, icons, Windows (`packaging/windows/`) and macOS (`packaging/macos/`) packaging files, container build/check scripts, and fallback third-party notices.
- `tools/`: Version validation, third-party notice generation, packaging scripts (`tools/package_*.py`), release archive verification, and Linux package check scripts.
