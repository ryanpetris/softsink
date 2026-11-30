# Instructions for agents working on Softsink

## Third-party notices

Keep third-party notices current for every Rust dependency and bundled component built into every packaged target: `x86_64-unknown-linux-gnu` (Linux), `x86_64-pc-windows-msvc` (Windows), `aarch64-apple-darwin` (macOS), and `aarch64-linux-android` (Android). `tools/package_host.py`, `tools/package_windows.py`, `tools/package_macos.py`, and `tools/package_android.py` each call `tools/dependency_notices.py` to generate `notices/`, `dependencies.json`, and `DEPENDENCIES.md`. `tools/check_linux_package.py` validates notices for Linux packages, and `tools/check_release_archive.py` validates them for the Windows zip, macOS zip, and Android APK.

### When to update

Review third-party notices whenever you change any of the following:

- Dependencies in `Cargo.toml` (including target-specific sections) or `Cargo.lock`.
- `assets/Inter-Regular.ttf`.
- `assets/Phosphor-Regular.ttf`.
- `pipewire`, `libspa-sys`, or the base images set by `resolute_base` and `trixie_base` in `justfile` (which override the default in `docker/host.Dockerfile` and supply `libpipewire-0.3-dev`).
- `turbojpeg` or `turbojpeg-sys` (which bundles `libjpeg-turbo`).
- `RUSTUP_TOOLCHAIN` in `docker/host.Dockerfile` or `.github/workflows/release.yml`.

`dependency_notices.record(output, target=LINUX_TARGET)` in `tools/dependency_notices.py` takes a target triple, defaulting to `LINUX_TARGET` (`x86_64-unknown-linux-gnu`). Each packaging script passes its target explicitly: `tools/package_host.py` (`x86_64-unknown-linux-gnu`), `tools/package_windows.py` (`x86_64-pc-windows-msvc`), `tools/package_macos.py` (`aarch64-apple-darwin`), and `tools/package_android.py` (`aarch64-linux-android`). It selects built crates and their features with `cargo tree` for that target, reads package details from `cargo metadata`, and skips the root package and dev-only dependencies.

### Finding missing notices

`tools/dependency_notices.py` selects crates and per-crate features with `cargo tree --locked --color never --target <triple> --edges normal,build`, reads package details (`license`, `authors`, `repository`, `source`, and the crate root for notice files and `.cargo_vcs_info.json`) from `cargo metadata --locked --format-version 1 --filter-platform <triple> --filter-platform <host>`, where the host platform covers dependencies of build scripts and proc macros, and copies regular files in each crate root whose uppercase name starts with `LICENSE`, `LICENCE`, `COPYING`, `NOTICE`, or `UNLICENSE`, plus `license_file` if set. Crates shipping none of those fall back to `packaging/notices/crates/<project>/`.

Find missing crate notices either by running `just check-package-host-tar` (fails with `Missing dependency notice: <name> <version>`) or with a fast host check after `cargo fetch --locked --target x86_64-unknown-linux-gnu` (using the default `LINUX_TARGET`):

```sh
python3 -c '
import json, pathlib, sys, tempfile
sys.path.insert(0, "tools")
import dependency_notices

with tempfile.TemporaryDirectory() as tmp:
    out = pathlib.Path(tmp)
    dependency_notices.record(out)
    data = json.loads((out / "dependencies.json").read_text())
    for crate in data["crates"]:
        if not crate["notices"]:
            print(crate["name"], crate["version"], crate["license"])
'
```

Notices must be complete for every packaged target (`x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `aarch64-apple-darwin`, and `aarch64-linux-android`). To check any non-Linux target on the host, run `cargo fetch --locked --target <triple>` first and call `dependency_notices.record(out, "<triple>")`.

`tools/check_linux_package.py` and `tools/check_release_archive.py` only fail when a crate has no notices at all; they do not warn when a fallback crate updates, leaves the graph, or starts shipping its own license file. On every `Cargo.lock` change, audit every directory under `packaging/notices/crates/` against the selected crates of every packaged target and their Cargo cache roots.

### Adding, updating, and removing crate fallbacks

For each selected crate that ships no license file:

1. Locate the upstream repository and exact revision from `dependencies.json` (`repository` and `vcs`) or `.cargo_vcs_info.json` in Cargo's cache.
2. Copy all matching license and third-party notice files from that release tag or commit (matching the crate's declared `license` field; include dual-license files and extra notices such as `accesskit`'s `LICENSE.chromium`).
3. Place files directly in `packaging/notices/crates/<project>/` with no subdirectories (`tools/dependency_notices.py` copies `glob("*")` with `shutil.copyfile`).
4. Map shared-repo crates in `SHARED_NOTICES` in `tools/dependency_notices.py` if needed (default `<project>` is the crate name; `ecolor`, `egui-wgpu`, `egui-winit`, `emath`, and `epaint` currently share `packaging/notices/crates/egui/`, and `block2`, `dispatch2`, `objc-sys`, and the `objc2-*` crates from the `objc2` repository share `packaging/notices/crates/objc2/`).
5. If `Cargo.lock` resolves multiple versions of a crate, verify the fallback applies to every resolved version or split the mapping in `tools/dependency_notices.py` if terms diverge.

When a crate leaves the graph or starts shipping its own license file, delete its `packaging/notices/crates/<project>/` directory only when no other selected crate or version uses it, and remove its name from `SHARED_NOTICES` in `tools/dependency_notices.py`.

### Bundled components and Rust notices

`tools/dependency_notices.py` always records `Inter` and `Phosphor Icons`, and conditionally records `PipeWire SPA headers` (when `pipewire` is in the target's selected graph) and `libjpeg-turbo` (along with the IJG attribution sentence in `DEPENDENCIES.md`, when `turbojpeg-sys` is in the target's selected graph). Linux packages require all four components (`tools/check_linux_package.py` checks that exact set), and Windows, macOS, and Android packages require `Inter`, `Phosphor Icons`, and `libjpeg-turbo` (`tools/check_release_archive.py` checks that exact set). Update all three scripts if you add, rename, or remove a component.

| Component | Source and files to check on update |
| --- | --- |
| `Inter` | Update `assets/Inter-LICENSE.txt` from the matching Inter release and verify `OFL-1.1` in `tools/dependency_notices.py`. |
| `Phosphor Icons` | Update `assets/Phosphor-LICENSE.txt` from the Phosphor Icons release matching `assets/Phosphor-Regular.ttf` and update `version` and `license` in `tools/dependency_notices.py`. |
| `PipeWire SPA headers` | Check PipeWire's `COPYING` for the `libpipewire-0.3-dev` version installed in `resolute_base` and `trixie_base`, update `packaging/notices/PipeWire-COPYING.txt` if changed, and verify `MIT` in `tools/dependency_notices.py`. |
| `libjpeg-turbo` | Check that `set(VERSION ...)` in `libjpeg-turbo/CMakeLists.txt`, `LICENSE.md`, and `README.ijg` still exist in `turbojpeg-sys`, verify `IJG and BSD-3-Clause and Zlib` matches `LICENSE.md`, and check the IJG attribution sentence in `DEPENDENCIES.md`. |

When changing `RUSTUP_TOOLCHAIN` in `docker/host.Dockerfile` or `.github/workflows/release.yml`, verify that `rust_notices` in `dependencies.json` (copied from `share/doc/rust` under `rustc --print sysroot`) remains populated.

### Verification

See [Building Softsink](docs/building.md) for prerequisites, `SOFTSINK_VERSION`, `HOST_ARCHIVE`, and `DOCKER=podman`. Rebuild and validate the Linux packages:

```sh
just check-package-host-tar
export HOST_ARCHIVE="build/release/softsink-${SOFTSINK_VERSION:-0.0.0}-linux-amd64.tar.gz"
just check-package-arch
just DEB_DISTRIBUTION=resolute check-package-deb
unset HOST_ARCHIVE
just DEB_DISTRIBUTION=trixie check-package-deb
```

On a Linux host with the Android prerequisites installed, build and check the Android APK:

```sh
python3 tools/package_android.py release
python3 tools/check_release_archive.py "build/release/softsink-${SOFTSINK_VERSION:-0.0.0}-android-arm64.apk" "${SOFTSINK_VERSION:-0.0.0}"
```

`tools/check_release_archive.py <artifact> <version>` validates the Linux tar, Windows zip, macOS zip, and Android APK (use `python -X utf8` on Windows). Windows and macOS packages are built and checked only on their own systems or in `.github/workflows/release.yml`.

## Documentation packaging

`tools/package_host.py`, `tools/package_windows.py`, `tools/package_macos.py`, and `tools/package_android.py` copy `README.md` and `docs/` into release packages, and `tools/check_release_archive.py` checks the exact `DOCUMENTS` set. Keep `DOCUMENTS` in `tools/check_release_archive.py` aligned whenever files are added to or removed from `docs/`.
