"""Unpack the source release's verified .crate files for an offline build."""
import hashlib
import json
from pathlib import Path, PurePosixPath
import tarfile

from package import ROOT, crates, need

vendor = ROOT / "target/vendor"
config = ROOT / "target/vendor.toml"
vendor.mkdir(parents=True, exist_ok=True)
count = 0
for ident, path in crates():
    files = {}
    with tarfile.open(path, "r:gz") as archive:
        for entry in archive:
            if entry.isdir():
                continue
            parts = PurePosixPath(entry.name).parts
            need(entry.isfile() and parts and parts[0] == ident and len(parts) > 1
                 and ".." not in parts and "\\" not in entry.name and ":" not in entry.name,
                 f"Unexpected path in {ident}")
            file = vendor.joinpath(*parts)
            need(file.resolve().is_relative_to((vendor / ident).resolve()), f"Unexpected destination in {ident}")
            file.parent.mkdir(parents=True, exist_ok=True)
            data = archive.extractfile(entry).read()
            file.write_bytes(data)
            files["/".join(parts[1:])] = hashlib.sha256(data).hexdigest()
    checksum = {"package": hashlib.sha256(path.read_bytes()).hexdigest(), "files": files}
    (vendor / ident / ".cargo-checksum.json").write_text(json.dumps(checksum), "utf-8")
    count += 1
config.write_text('[source.crates-io]\nreplace-with = "vendored"\n[source.vendored]\n'
                  'directory = ' + json.dumps(vendor.as_posix()) + '\n', "utf-8")
print(f"Prepared {count} packages. Run scripts/build.ps1 -Offline from PowerShell.")
