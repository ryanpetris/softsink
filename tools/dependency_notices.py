"""Record the selected Cargo graph and preserve its redistribution notices."""
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess

LINUX_TARGET = "x86_64-unknown-linux-gnu"

# Crates that ship no notices and share their upstream repository's fallback
# directory under `packaging/notices/crates/`.
SHARED_NOTICES = {
    **dict.fromkeys(("ecolor", "egui-wgpu", "egui-winit", "emath", "epaint"), "egui"),
    **dict.fromkeys((
        "block2", "dispatch2", "objc-sys", "objc2-app-kit", "objc2-audio-toolbox",
        "objc2-av-foundation", "objc2-core-audio", "objc2-core-audio-types",
        "objc2-core-foundation", "objc2-core-graphics", "objc2-core-media", "objc2-core-video",
        "objc2-encode", "objc2-foundation", "objc2-io-kit", "objc2-metal", "objc2-quartz-core",
    ), "objc2"),
}


def record(output, target=LINUX_TARGET):
    rust = subprocess.check_output(["rustc", "--version", "--verbose"], text=True).strip()
    host = re.search(r"^host: (\S+)$", rust, re.MULTILINE)[1]
    # Build scripts and proc macros run on the host, so their dependencies
    # resolve for the host platform rather than the target.
    metadata = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--format-version", "1",
        "--filter-platform", target, "--filter-platform", host,
    ]))
    tree = subprocess.check_output([
        "cargo", "tree", "--locked", "--color", "never", "--target", target, "--edges", "normal,build",
        "--prefix", "none", "--format", "{p}\t{f}",
    ], text=True)
    selected = {}
    for line in tree.splitlines():
        package, features = line.removesuffix(" (*)").split("\t", 1)
        name, version, *_ = package.split()
        selected.setdefault((name, version.removeprefix("v")), set()).update(
            filter(None, features.split(",")))

    def copy(source, name):
        destination = output / "notices" / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, destination)
        return {"file": destination.relative_to(output).as_posix(),
                "sha256": hashlib.sha256(destination.read_bytes()).hexdigest()}

    notice_sources = Path("packaging/notices")
    crates = []
    roots = {}
    for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        key = (package["name"], package["version"])
        if key not in selected or package["id"] == metadata["resolve"]["root"]:
            continue
        root = Path(package["manifest_path"]).parent
        roots[package["name"]] = root
        prefix = f"crates/{package['name']}-{package['version']}"
        paths = {path for path in root.iterdir() if path.is_file() and path.name.upper().startswith(
            ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE"))}
        if package["license_file"]:
            paths.add(root / package["license_file"])
        texts = [copy(path, f"{prefix}/{path.relative_to(root)}") for path in sorted(paths)]
        if not texts:
            project = SHARED_NOTICES.get(package["name"], package["name"])
            texts = [copy(path, f"{prefix}/{path.name}")
                     for path in sorted((notice_sources / "crates" / project).glob("*"))]
        vcs = root / ".cargo_vcs_info.json"
        crates.append({
            **{key: package[key] for key in ("name", "version", "license", "authors", "repository", "source")},
            "features": sorted(selected[key]),
            "notices": texts,
            "vcs": json.loads(vcs.read_text()) if vcs.is_file() else None,
        })

    sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())
    rust_docs = sysroot / "share/doc/rust"
    rust_notices = [copy(path, "rust/" + str(path.relative_to(rust_docs)))
                    for path in sorted(rust_docs.glob("COPYRIGHT*.html"))
                    + sorted((rust_docs / "licenses").glob("*")) if path.is_file()]
    bundled = [
        {"name": "Inter", "license": "OFL-1.1",
         "notices": [copy(Path("assets/Inter-LICENSE.txt"), "inter/LICENSE.txt")]},
        {"name": "Phosphor Icons", "license": "MIT", "version": "2.1",
         "notices": [copy(Path("assets/Phosphor-LICENSE.txt"), "phosphor/LICENSE.txt")]},
    ]
    if "pipewire" in roots:
        bundled.append({"name": "PipeWire SPA headers", "license": "MIT",
                        "notices": [copy(notice_sources / "PipeWire-COPYING.txt", "pipewire-spa/COPYING")]})
    ijg_attribution = ""
    if "turbojpeg-sys" in roots:
        jpeg = roots["turbojpeg-sys"] / "libjpeg-turbo"
        jpeg_version = re.search(r"^set\(VERSION ([\d.]+)\)", (jpeg / "CMakeLists.txt").read_text(),
                                 re.MULTILINE)[1]
        bundled.append({"name": "libjpeg-turbo", "version": jpeg_version, "license": "IJG and BSD-3-Clause and Zlib",
                        "notices": [copy(jpeg / name, f"libjpeg-turbo/{name}") for name in ("LICENSE.md", "README.ijg")]})
        ijg_attribution = "\nThis software is based in part on the work of the Independent JPEG Group.\n"
    inventory = {"target": target, "rustc": rust, "crates": crates,
                 "bundled": bundled, "rust_notices": rust_notices}
    (output / "dependencies.json").write_text(json.dumps(inventory, indent=2) + "\n")
    (output / "DEPENDENCIES.md").write_text(
        "# Dependency inventory\n\n"
        "`dependencies.json` lists the selected Rust dependencies, including build dependencies, "
        "and the fonts and native code bundled in the executable. "
        "`notices/` contains the available license and notice files.\n" + ijg_attribution
    )
