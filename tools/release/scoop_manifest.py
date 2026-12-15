#!/usr/bin/env python3
"""Writes the Scoop manifest (bucket/dp-lslviz.json) for a published release.

    python3 tools/release/scoop_manifest.py 0.1.0 SHA256SUMS bucket/dp-lslviz.json

Scoop downloads two archives and unpacks them into the same folder:
- our Windows archive without liblsl (`…-windows-x86_64-nolsl.zip`): the
  executables, the Microsoft runtime DLLs and the license files;
- the official liblsl release, the same file `cargo fetch-liblsl` pins
  (version and SHA-256 are read from tools/fetch-liblsl/src/main.rs, so there
  is one place to change them); its lsl.dll is moved next to our executables.

Python standard library only; run from the repository root.
"""

import json
import re
import sys
from pathlib import Path

REPO = "https://github.com/matthiasdold/dp-lslviz"
FETCH_LIBLSL = Path("tools/fetch-liblsl/src/main.rs")
LIBLSL_FILE_RE = r"liblsl-[0-9.]+-Win_amd64\.zip"


def liblsl_pin() -> tuple[str, str, str]:
    """(base URL, file name, sha256) of the Windows x64 liblsl archive."""
    src = FETCH_LIBLSL.read_text(encoding="utf-8")
    base = re.search(r'const BASE_URL: &str = "([^"]+)";', src).group(1)
    m = re.search(rf'file: "({LIBLSL_FILE_RE})",\s*sha256: "([0-9a-f]{{64}})"', src)
    if not m:
        sys.exit(f"no Windows x64 liblsl pin found in {FETCH_LIBLSL}")
    return base, m.group(1), m.group(2)


def our_hash(sums: Path, name: str) -> str:
    for line in sums.read_text(encoding="utf-8").splitlines():
        digest, _, file = line.partition("  ")
        if file.strip().lstrip("*") == name:
            return digest.strip()
    sys.exit(f"{name} is not listed in {sums}")


def main() -> int:
    if len(sys.argv) != 4:
        sys.exit("usage: scoop_manifest.py <version> <SHA256SUMS> <output.json>")
    version, sums, output = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3])
    ours = f"dp-lslviz-{version}-windows-x86_64-nolsl.zip"
    base, liblsl_zip, liblsl_sha = liblsl_pin()
    liblsl_dir = liblsl_zip.removesuffix(".zip")  # the archive's top folder

    manifest = {
        "version": version,
        "description": "Fast, light viewer for live LSL streams and XDF recordings",
        "homepage": "https://matthiasdold.github.io/dp-lslviz/",
        "license": "MIT",
        "architecture": {
            "64bit": {
                "url": [f"{REPO}/releases/download/v{version}/{ours}", base + liblsl_zip],
                "hash": [our_hash(sums, ours), liblsl_sha],
                # Our archive into the app folder, liblsl's into a subfolder.
                "extract_to": ["", "liblsl"],
            }
        },
        "installer": {
            "script": [
                f'Move-Item "$dir\\liblsl\\{liblsl_dir}\\bin\\lsl.dll" "$dir\\lsl.dll" -Force',
                'Remove-Item "$dir\\liblsl" -Recurse -Force',
            ]
        },
        "bin": ["dp-lslviz-cli.exe", "xdf-replay.exe"],
        "shortcuts": [["dp-lslviz.exe", "dp-lslviz"]],
        "notes": "Start dp-lslviz from the Start menu; dp-lslviz-cli and xdf-replay are on the PATH.",
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(manifest, indent=4) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {output} for {version}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
