"""Package the tested Windows files. This script does not run cargo."""
import argparse
import collections
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text("utf-8"))["package"]["version"]
RELEASE = ROOT / "target/x86_64-pc-windows-msvc/release"
EXES = [RELEASE / "siege-music.exe", RELEASE / "siege-music-video.exe"]
META = ROOT / "target/release-meta"
NOTICES = META / "ThirdPartyNotices.txt"
DIST = ROOT / "target/dist"
INSTALLER = DIST / "SiegeMusicSetup.exe"
SOURCE = DIST / f"SiegeMusic-{VERSION}-source.zip"
PROJECT = "https://github.com/tutlouise/siege-music-releases"
CHECKSUMS = DIST / "SHA256SUMS.txt"


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def need(condition, message):
    if not condition:
        raise SystemExit(message)


def crates():
    """Only unmodified archives pinned in Cargo.lock can enter the release."""
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text("utf-8"))["package"]
    for pkg in packages:
        if "source" not in pkg:
            need(pkg["name"] == "siege-music" and pkg["version"] == VERSION, "Unexpected local crate")
            continue
        need(pkg["source"] == "registry+https://github.com/rust-lang/crates.io-index", "Unexpected registry")
        ident = pkg["name"] + "-" + pkg["version"]
        local = ROOT / "crates" / (ident + ".crate")
        paths = [local] if local.exists() else (cargo / "registry/cache").glob("index.crates.io-*/" + local.name)
        archive = next((p for p in paths if sha(p) == pkg["checksum"]), None)
        need(archive is not None, f"Fetch the locked dependencies before packaging. Missing {ident}")
        yield ident, archive


def notices():
    """Combine the package notices, including the font and embedded JS licenses."""
    texts = collections.defaultdict(list)
    listing = []
    pattern = re.compile(r"^(?:licen[cs]e|copyright|copying|notice|unlicense|authors|ofl|ufl)(?:[-._].*)?$", re.I)
    for ident, path in crates():
        with tarfile.open(path, "r:gz") as archive:
            info = tomllib.loads(archive.extractfile(f"{ident}/Cargo.toml").read().decode())["package"]
            authors = ", ".join(a.split("<")[0].strip() for a in info.get("authors", []))
            listing.append(f"{ident}  |  {info['license']}  |  {authors or 'see package source'}")
            for item in archive:
                entry = Path(item.name)
                if not item.isfile() or item.size > 300_000:
                    continue
                if not pattern.match(entry.name) and not (ident.startswith("epaint_default_fonts-") and entry.suffix == ".txt"):
                    continue
                raw = archive.extractfile(item).read()
                if b"\x00" in raw:
                    continue
                text = raw.decode("utf-8-sig", "replace").replace("\r\n", "\n").strip()
                if text:
                    texts[text].append(item.name)
    parts = [
        f"Siege Music {VERSION}\nCopyright 2026 Siege Music contributors\nGPL-3.0-or-later. See License.txt.",
        f"Source code for this version and its dependencies\n{PROJECT}/releases/download/v{VERSION}/{SOURCE.name}",
        "The Symphonia components are available under the Mozilla Public License 2.0.\n"
        "The archive includes the original sources and notices for each dependency in Cargo.lock.\n"
        "Some packages support other platforms and are not used in the Windows player.",
        "\n".join(listing),
        (ROOT / "licenses/MPL-2.0.txt").read_text("utf-8"),
    ]
    for text, paths in texts.items():
        parts.extend(["\n".join(paths), text])
    META.mkdir(parents=True, exist_ok=True)
    NOTICES.write_text("\n\n".join(parts).strip() + "\n", encoding="utf-8")
    print(f"Notices for {len(listing)} packages, {len(texts)} distinct texts.")


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def source():
    # The public Git commit and checksum-verified crate archives only.
    need(not git("status", "--porcelain", "--untracked-files=no"), "Commit the final sources first")
    tree = git("ls-tree", "-r", "--name-only", "-z", "HEAD").decode().split("\0")
    allowed = {"src", "scripts", "licenses", "docs", "assets", "README.md", "LICENSE",
               "Cargo.lock", "Cargo.toml", "CHANGELOG.md", "build.rs", ".gitignore", ".gitattributes"}
    prefix = f"SiegeMusic-{VERSION}/"
    DIST.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(SOURCE, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=8) as out:
        for entry in filter(None, tree):
            need(entry.split("/")[0] in allowed and ".." not in Path(entry).parts, f"Review {entry}")
            out.writestr(prefix + entry, git("show", "HEAD:" + entry))
        out.writestr(prefix + "REVISION", git("rev-parse", "HEAD"))
        for _, archive in crates():
            out.write(archive, prefix + "crates/" + archive.name, compress_type=zipfile.ZIP_STORED)
    with zipfile.ZipFile(SOURCE, "r") as check:
        need(check.testzip() is None, "Source archive failed verification")
    print(SOURCE.name, SOURCE.stat().st_size, sha(SOURCE))


def installer():
    need(NOTICES.is_file(), "Run package.py notices first")
    need(not git("status", "--porcelain", "--untracked-files=no"), "Commit the release before packaging")
    head = git("rev-parse", "HEAD").decode().strip()
    built = subprocess.check_output([EXES[0], "--version"]).decode().strip()
    need(built == f"siege-music {VERSION} {head}", "The player and source revisions must match")
    for exe in EXES:
        data = exe.read_bytes().lower()
        need(data[:2] == b"mz", "Invalid player executable")
        for marker in ("\\users\\", "/users/", "/home/"):
            for encoding in ("utf-8", "utf-16-le"):
                need(marker.encode(encoding) not in data, f"Home directory reference in {exe.name}")
    nsis = shutil.which("makensis") or Path(os.environ["LOCALAPPDATA"]) / "Programs/NSIS/makensis.exe"
    size = sum(p.stat().st_size for p in [*EXES, NOTICES, ROOT / "LICENSE"]) // 1024 + 256
    DIST.mkdir(parents=True, exist_ok=True)
    subprocess.run([nsis, "/INPUTCHARSET", "UTF8", "/V3", f"/DVERSION={VERSION}", f"/DSIZE_KB={size}",
                    ROOT / "scripts/setup.nsi"], cwd=ROOT, check=True)
    print(INSTALLER.name, INSTALLER.stat().st_size, sha(INSTALLER))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["notices", "source", "installer", "checksums"])
    action = parser.parse_args().action
    if action == "checksums":
        CHECKSUMS.write_text("".join(f"{sha(p)}  {p.name}\n" for p in [INSTALLER, SOURCE]), encoding="ascii", newline="\n")
        print(CHECKSUMS.read_text())
    else:
        {"notices": notices, "source": source, "installer": installer}[action]()
