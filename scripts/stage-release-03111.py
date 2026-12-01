
from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import struct
import tarfile
from datetime import datetime, timezone
from pathlib import Path
from zipfile import ZipFile

VERSION = "0.31.11"
URL = "https://github.com/Mohammedorax/OraxDesk/releases/download/" + VERSION + "/"
PACKAGE_SETS = {
    "deskvncviewer-windows-x64": {
        f"OraxDesk_{VERSION}_x64-setup.exe", f"OraxDesk_{VERSION}_x64-setup.exe.sig",
        f"OraxDesk_{VERSION}_x64_en-US.msi", f"OraxDesk_{VERSION}_x64_en-US.msi.sig",
    },
    "deskvncviewer-linux-x64": {
        f"OraxDesk_{VERSION}_amd64.deb", f"OraxDesk-{VERSION}-1.x86_64.rpm",
        f"OraxDesk_{VERSION}_amd64.AppImage",
    },
    "deskvncviewer-macos-universal": {f"OraxDesk_{VERSION}_universal.dmg"},
    "deskvnc-support-windows": {"OraxDesk-Support-Windows.zip"},
    "deskvnc-support-linux": {"OraxDesk-Support-Linux-x86_64.tar.gz"},
    "deskvnc-support-macos": {"OraxDesk-Support-macOS.zip"},
}


def sha256(path: Path) -> str:
    with path.open("rb") as data:
        return hashlib.file_digest(data, "sha256").hexdigest()


def verify_artifact(root: Path, group: str) -> list[Path]:
    folder = root / group
    expected = PACKAGE_SETS[group]
    manifests = list(folder.glob("SHA256SUMS-*.txt"))
    if len(manifests) != 1:
        raise ValueError(f"{group}: expected one checksum manifest")
    paths = {file.name: file for file in folder.iterdir() if file.is_file()}
    if set(paths) != expected | {manifests[0].name}:
        raise ValueError(f"{group}: unexpected packaging results: {sorted(paths)}")

    checks = {}
    for line in manifests[0].read_text(encoding="utf-8-sig").splitlines():
        match = re.fullmatch(r"([0-9a-fA-F]{64})\s+\*?(.+)", line)
        if not match:
            raise ValueError(f"{group}: malformed checksum")
        digest, name = match.groups()
        name = name.removeprefix("./")
        if name in checks:
            raise ValueError(f"{group}: duplicate entry {name}")
        checks[name] = digest.lower()
    if set(checks) != expected:
        raise ValueError(f"{group}: checksum manifest omits or adds packages")

    for name in sorted(expected):
        path = paths[name]
        actual = sha256(path)
        if actual != checks[name] or path.stat().st_size <= 0:
            raise ValueError(f"{group}: checksum mismatch {name}")
        print(f"PASS {group} {name} {actual}")

    if group == "deskvnc-support-macos":
        with ZipFile(paths["OraxDesk-Support-macOS.zip"]) as archive:
            member = "OraxDesk Support.app/Contents/MacOS/boundary"
            plist = "OraxDesk Support.app/Contents/Info.plist"
            import plistlib
            if plistlib.loads(archive.read(plist))["CFBundleShortVersionString"] != VERSION:
                raise ValueError("macOS Support version mismatch")
            with archive.open(member) as exe:
                magic, slices = struct.unpack(">II", exe.read(8))
                if magic not in (0xCAFEBABE, 0xCAFEBABF) or slices != 2:
                    raise ValueError("macOS Support binary is not universal")

    if group == "deskvnc-support-linux":
        with tarfile.open(paths["OraxDesk-Support-Linux-x86_64.tar.gz"], "r:gz") as archive:
            member = archive.getmember("deskvnc-support")
            with archive.extractfile(member) as exe:
                header = exe.read(20)
            if not member.isfile() or not member.mode & 0o111 or not header.startswith(b"\x7fELF\x02\x01"):
                raise ValueError("Linux Support archive has an invalid executable")
            if struct.unpack_from("<H", header, 18)[0] != 62:
                raise ValueError("Linux Support executable is not x86-64")

    if group == "deskvnc-support-windows":
        with ZipFile(paths["OraxDesk-Support-Windows.zip"]) as archive:
            if archive.namelist() != ["OraxDesk Support.exe"] or archive.testzip():
                raise ValueError("Windows Support archive is malformed")
            with archive.open("OraxDesk Support.exe") as exe:
                if exe.read(2) != b"MZ":
                    raise ValueError("Windows Support archive has an invalid executable")
    return [paths[name] for name in sorted(expected)]


def stage_release(root: Path) -> None:
    publish = root / "upload"
    publish.mkdir(exist_ok=True)
    paths = [path for group in PACKAGE_SETS for path in verify_artifact(root, group)]
    for path in paths:
        dest = publish / path.name
        if dest.exists() and sha256(dest) != sha256(path):
            raise ValueError(f"staged file already differs: {dest}")
        if not dest.exists():
            shutil.copyfile(path, dest)

    setup = f"OraxDesk_{VERSION}_x64-setup.exe"
    msi = f"OraxDesk_{VERSION}_x64_en-US.msi"
    platforms = {}
    for key, asset in {"windows-x86_64": setup, "windows-x86_64-nsis": setup,
                       "windows-x86_64-msi": msi}.items():
        platforms[key] = {
            "url": URL + asset,
            "signature": (publish / (asset + ".sig")).read_text(encoding="utf-8-sig").strip(),
        }
    manifest = publish / "latest.json"
    manifest.write_text(json.dumps({
        "version": VERSION,
        "notes": "OraxDesk 0.31.11 updates SSH, SQLite and other Rust dependencies.",
        "pub_date": datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z"),
        "platforms": platforms,
    }, indent=2) + "\n", encoding="utf-8")
    published = sorted([path.name for path in paths] + [manifest.name])
    (publish / "SHA256SUMS.txt").write_text("".join(
        f"{sha256(publish / name)}  {name}\n" for name in published
    ), encoding="ascii")


parser = argparse.ArgumentParser()
parser.add_argument("root", type=Path)
parser.add_argument("--artifact", choices=PACKAGE_SETS)
args = parser.parse_args()
if args.artifact:
    verify_artifact(args.root, args.artifact)
else:
    stage_release(args.root)
