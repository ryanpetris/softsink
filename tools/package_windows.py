"""Package the Windows executable, documentation, and notices."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import time
import zipfile

import dependency_notices
from version import version

TARGET = "x86_64-pc-windows-msvc"


def package(binary, output):
    release = version()
    name = f"softsink-{release}-windows-amd64"
    epoch = int(os.environ.get("SOURCE_DATE_EPOCH") or time.time())
    # ZIP dates cannot precede 1980.
    date = time.gmtime(max(epoch, 315532800))[:6]
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as temporary:
        root = Path(temporary) / name
        root.mkdir()
        shutil.copyfile(binary, root / "softsink.exe")
        for source in ("LICENSE", "README.md"):
            shutil.copyfile(source, root / source)
        shutil.copytree("docs", root / "docs")
        (root / "VERSION").write_bytes(f"{release}\n".encode("ascii"))
        dependency_notices.record(root, TARGET)
        inventory = json.loads((root / "dependencies.json").read_text(encoding="utf-8"))
        for crate in inventory["crates"]:
            if not crate["notices"]:
                raise ValueError(f"Missing dependency notice: {crate['name']} {crate['version']}")
        files = sorted(path for path in root.rglob("*") if path.is_file())
        (root / "SHA256SUMS").write_bytes("".join(
            f"{hashlib.sha256(path.read_bytes()).hexdigest()}  ./{path.relative_to(root).as_posix()}\n"
            for path in files).encode("utf-8"))
        archive = Path(temporary) / f"{name}.zip"
        with zipfile.ZipFile(archive, "w") as zipped:
            for path in sorted(root.rglob("*")):
                if path.is_file():
                    member = zipfile.ZipInfo(path.relative_to(root.parent).as_posix(), date)
                    member.create_system = 0
                    zipped.writestr(member, path.read_bytes(), compress_type=zipfile.ZIP_DEFLATED)
        archive.replace(output / archive.name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    package(args.binary, args.output)
