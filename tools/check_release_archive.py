"""Check release archive contents."""
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import plistlib
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

DOCUMENTS = {"README.md", "docs/building.md", "docs/installation.md",
             "docs/usage.md", "DEPENDENCIES.md", "dependencies.json", "VERSION"}
DESKTOP = "dev.petris.softsink"
PORTABLE = DOCUMENTS | {"softsink", "LICENSE", "SHA256SUMS",
                        f"{DESKTOP}.desktop", f"{DESKTOP}.png", f"{DESKTOP}.svg"}


def check_elf(path):
    elf = subprocess.run(
        ["readelf", "--file-header", "--program-headers", "--wide", str(path)],
        env={**os.environ, "LC_ALL": "C"}, capture_output=True, text=True,
    )
    fields = {key: value.strip() for key, _, value in (
        line.strip().partition(":") for line in elf.stdout.splitlines()
    )}
    if (elf.returncode or elf.stderr or fields.get("Class") != "ELF64"
            or fields.get("Data") != "2's complement, little endian"
            or fields.get("OS/ABI") not in {"UNIX - System V", "UNIX - GNU"}
            or fields.get("Machine") != "Advanced Micro Devices X86-64"
            or fields.get("Type") not in {"EXEC (Executable file)", "DYN (Position-Independent Executable file)"}
            or "\n  LOAD " not in elf.stdout):
        raise ValueError("Distribution packages require a Linux x86-64 executable")


def check(path, version):
    prefix = f"softsink-{version}-linux-amd64"
    with tarfile.open(path, "r:gz") as archive:
        files = {}
        seen = set()
        for member in archive:
            name = PurePosixPath(member.name)
            if not name.parts or name.parts[0] != prefix or ".." in name.parts or name in seen:
                raise ValueError(f"Unexpected archive path: {member.name}")
            seen.add(name)
            relative = str(name.relative_to(prefix))
            mode = 0o755 if member.isdir() or relative == "softsink" else 0o644
            if not (member.isdir() or member.isfile()) or member.mode != mode:
                raise ValueError(f"Unexpected archive type or mode: {member.name}")
            if member.isfile():
                files[relative] = member
        if not PORTABLE <= files.keys():
            raise ValueError(f"Missing archive files: {sorted(PORTABLE - files.keys())}")
        if any(not name.startswith("notices/") for name in files.keys() - PORTABLE):
            raise ValueError("Unexpected files in the archive")
        if archive.extractfile(files["VERSION"]).read() != version.encode("ascii") + b"\n":
            raise ValueError("Archive version does not match SOFTSINK_VERSION")
        with tempfile.TemporaryDirectory() as work:
            binary = Path(work) / "softsink"
            with archive.extractfile(files["softsink"]) as source, binary.open("wb") as destination:
                shutil.copyfileobj(source, destination)
            check_elf(binary)
        checksums = "".join(
            f"{hashlib.sha256(archive.extractfile(files[name]).read()).hexdigest()}  ./{name}\n"
            for name in sorted(files.keys() - {"SHA256SUMS"})
        )
        if archive.extractfile(files["SHA256SUMS"]).read().decode("utf-8") != checksums:
            raise ValueError("Archive checksums do not match its payload")
        return int(files["VERSION"].mtime)


def check_notices(archive, prefix, files, target):
    inventory = json.loads(archive.read(prefix + "dependencies.json"))
    components = inventory["bundled"]
    crates = inventory["crates"]
    rust = inventory["rust_notices"]
    bundled = {component["name"] for component in components}
    if (inventory["target"] != target or not crates or not rust
            or bundled != {"Inter", "Phosphor Icons", "libjpeg-turbo"}):
        raise ValueError("Incomplete dependency inventory or incorrect target")
    notices = list(rust)
    for component in crates + components:
        if not component["notices"]:
            raise ValueError(f"Missing dependency notice: {component['name']}")
        notices.extend(component["notices"])
    if {name for name in files if name.startswith("notices/")} != {notice["file"] for notice in notices}:
        raise ValueError("Archive notice files do not match the dependency inventory")
    for notice in notices:
        name = notice["file"]
        if hashlib.sha256(archive.read(prefix + name)).hexdigest() != notice["sha256"]:
            raise ValueError(f"Incorrect notice contents: {name}")


def check_pe(stream):
    header = stream.read(64)
    if len(header) != 64 or header[:2] != b"MZ":
        raise ValueError("Expected a Windows PE executable")
    # The DOS header points to the PE signature, COFF header, and optional header.
    stream.seek(int.from_bytes(header[60:64], "little"))
    header = stream.read(94)
    machine = int.from_bytes(header[4:6], "little")
    characteristics = int.from_bytes(header[22:24], "little")
    executable_image, dll = 0x0002, 0x2000
    optional_magic = int.from_bytes(header[24:26], "little")
    subsystem = int.from_bytes(header[92:94], "little")
    if (header[:4] != b"PE\0\0" or (machine, optional_magic, subsystem) != (0x8664, 0x20B, 2)
            or not characteristics & executable_image or characteristics & dll):
        raise ValueError("Expected a Windows x86-64 GUI executable")


def check_zip(path, version):
    with zipfile.ZipFile(path) as archive:
        members = archive.infolist()
        if len({member.filename for member in members}) != len(members):
            raise ValueError("Duplicate archive member names")
        names = {member.filename for member in members if not member.is_dir()}
        required = DOCUMENTS | {"LICENSE"}
        if path.suffix == ".apk":
            prefix, target = "assets/", "aarch64-linux-android"
            binary = "lib/arm64-v8a/libsoftsink.so"
            if not {"AndroidManifest.xml", "classes.dex", binary} <= names:
                raise ValueError("Missing APK manifest, classes, or arm64 library")
            with archive.open(binary) as stream:
                header = stream.read(20)
            if header[:6] != b"\x7fELF\x02\x01" or header[16:20] != b"\x03\x00\xb7\x00":
                raise ValueError("Expected an Android arm64 shared library")
        elif path.stem.endswith("-windows-amd64"):
            prefix, target = f"softsink-{version}-windows-amd64/", "x86_64-pc-windows-msvc"
            with archive.open(prefix + "softsink.exe") as stream:
                check_pe(stream)
        elif path.stem.endswith("-macos-arm64"):
            prefix, target = f"softsink-{version}-macos-arm64/", "aarch64-apple-darwin"
            bundle = "Softsink.app/Contents/"
            binary = prefix + bundle + "MacOS/softsink"
            required |= {bundle + "Resources/Softsink.icns", bundle + "_CodeSignature/CodeResources"}
            info = plistlib.loads(archive.read(prefix + bundle + "Info.plist"))
            if info["CFBundleExecutable"] != "softsink" or info["CFBundleVersion"] != version:
                raise ValueError("Incorrect macOS bundle executable or version")
            with archive.open(binary) as stream:
                header = stream.read(16)
            mh_execute = b"\x02\x00\x00\x00"
            filetype = header[12:16]
            mode = archive.getinfo(binary).external_attr >> 16
            if (header[:8] != b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01" or filetype != mh_execute
                    or not mode & 0o111):
                raise ValueError("Expected an executable macOS arm64 binary")
        else:
            raise ValueError(f"Unknown release archive: {path.name}")

        files = {name.removeprefix(prefix) for name in names if name.startswith(prefix)}
        if path.suffix == ".zip":
            required.add("SHA256SUMS")
            if len(files) != len(names):
                raise ValueError("Unexpected files outside the archive root")
        if not required <= files:
            raise ValueError(f"Missing archive files: {sorted(required - files)}")
        docs = {name for name in files if name.startswith("docs/")}
        if docs != {name for name in DOCUMENTS if name.startswith("docs/")}:
            raise ValueError("Unexpected documentation files in the archive")
        check_notices(archive, prefix, files, target)
        if archive.read(prefix + "VERSION") != version.encode("ascii") + b"\n":
            raise ValueError("Archive version does not match SOFTSINK_VERSION")
        if path.suffix == ".zip":
            checksums = sorted(
                f"{hashlib.sha256(archive.read(prefix + name)).hexdigest()}  ./{name}"
                for name in files - {"SHA256SUMS"}
            )
            if sorted(archive.read(prefix + "SHA256SUMS").decode("utf-8").splitlines()) != checksums:
                raise ValueError("Archive checksums do not match its payload")
    print(f"Checked {path.name}")


if __name__ == "__main__":
    archive, version = sys.argv[1:]
    path = Path(archive)
    if path.suffix in {".zip", ".apk"}:
        check_zip(path, version)
    else:
        print(check(path, version))
