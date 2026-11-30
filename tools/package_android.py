"""Build the arm64 native library, notices, and Android packages."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess

import dependency_notices
from version import version

ROOT = Path(__file__).resolve().parents[1]
ANDROID = ROOT / "android"
BUILD = ANDROID / "build"
TARGET = "aarch64-linux-android"


def native(release):
    env = os.environ.copy()
    ndk = Path(env["ANDROID_NDK_HOME"])
    env["CMAKE_TOOLCHAIN_FILE_aarch64_linux_android"] = str(ndk / "build/cmake/android.toolchain.cmake")
    subprocess.run(["cargo", "ndk", "-t", "arm64-v8a", "-P", "29", "-o", BUILD / "native",
                    "rustc", "--locked", "--release", "--lib", "--crate-type", "cdylib"], check=True, env=env)
    assets = BUILD / "assets"
    if assets.exists():
        shutil.rmtree(assets)
    assets.mkdir(parents=True)
    dependency_notices.record(assets, TARGET)
    inventory = json.loads((assets / "dependencies.json").read_text())
    for crate in inventory["crates"]:
        if not crate["notices"]:
            raise SystemExit(f"Missing dependency notice: {crate['name']} {crate['version']}")
    if not inventory["rust_notices"]:
        raise SystemExit("Missing Rust notices")
    for name in ("LICENSE", "README.md"):
        shutil.copyfile(name, assets / name)
    (assets / "VERSION").write_text(release + "\n", encoding="ascii")
    shutil.copytree("docs", assets / "docs")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("variant", choices=["native", "release", "debug"])
    args = parser.parse_args()
    os.chdir(ROOT)
    release = version()
    if args.variant == "native":
        native(release)
        return
    debug = args.variant == "debug"
    subprocess.run([ANDROID / "gradlew", "-p", ANDROID,
                    "assembleDebug" if debug else "assembleRelease"], check=True)
    directory = BUILD / "outputs/apk" / args.variant
    entry = json.loads((directory / "output-metadata.json").read_text())["elements"]
    if len(entry) != 1:
        raise SystemExit(f"Expected one {args.variant} APK")
    source = directory / entry[0]["outputFile"]
    suffix = "-debug" if debug else ""
    output = ROOT / "build/release" / f"softsink-{release}-android-arm64{suffix}.apk"
    output.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, output)
    print(output)


if __name__ == "__main__":
    main()
