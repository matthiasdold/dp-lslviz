#!/usr/bin/env python3
"""Collects the licenses of every crate compiled into the release binaries.

Release archives must carry the license texts of the third-party code inside
them (MIT and Apache-2.0 both ask for it). This walks Cargo's dependency graph
for one target, from the given packages, following normal dependencies only
(build scripts and dev-dependencies don't end up in the binary), and writes
each crate's name, version, license expression and license files.

Usage (from the repository root):
    python3 tools/release/third_party_licenses.py \
        --target x86_64-pc-windows-msvc --root lslviz-app --root xdf-replay \
        --output THIRD-PARTY-LICENSES.txt

Python standard library only; needs `cargo` on the PATH.
"""

import argparse
import json
import subprocess
import sys
from pathlib import Path

# File names (case-insensitive prefixes) that hold license texts in a crate.
LICENSE_PREFIXES = ("license", "licence", "copying", "notice", "unlicense", "copyright")
# Subfolders whose text files are license texts too (e.g. the font licenses
# of epaint_default_fonts live in fonts/).
LICENSE_DIRS = ("licenses", "license", "fonts")

# Standard license texts (from SPDX), appended once for crates that ship no
# license file of their own.
SPDX_DIR = Path(__file__).resolve().parents[2] / "packaging" / "licenses" / "spdx"


def metadata(target: str) -> dict:
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return json.loads(out)


def reachable(meta: dict, roots: list[str]) -> list[dict]:
    """Packages reachable from `roots` through normal dependencies."""
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    by_name = {p["name"]: p["id"] for p in meta["packages"] if p["id"] in meta["workspace_members"]}
    missing = [r for r in roots if r not in by_name]
    if missing:
        sys.exit(f"not a workspace package: {', '.join(missing)}")
    seen: set[str] = set()
    todo = [by_name[r] for r in roots]
    while todo:
        pid = todo.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]["deps"]:
            # kind None = normal dependency ("build" and "dev" are left out).
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    return sorted(
        (packages[p] for p in seen if p not in meta["workspace_members"]),
        key=lambda p: (p["name"], p["version"]),
    )


def license_files(package: dict) -> list[Path]:
    root = Path(package["manifest_path"]).parent
    files = [f for f in root.iterdir() if f.is_file() and f.name.lower().startswith(LICENSE_PREFIXES)]
    for sub in root.iterdir():
        if sub.is_dir() and sub.name.lower() in LICENSE_DIRS:
            files += [f for f in sub.iterdir() if f.is_file() and f.suffix.lower() in (".txt", ".md", "")]
    if package.get("license_file"):
        named = root / package["license_file"]
        if named.is_file() and named not in files:
            files.append(named)
    return sorted(files, key=lambda f: str(f.relative_to(root)).lower())


def spdx_ids(expression: str) -> list[str]:
    """License ids in an SPDX expression ("MIT OR Apache-2.0" → both)."""
    words = expression.replace("(", " ").replace(")", " ").replace("/", " ").split()
    return [w for w in words if w not in ("OR", "AND", "WITH")]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--target", required=True, help="Rust target triple, e.g. x86_64-pc-windows-msvc")
    ap.add_argument("--root", action="append", required=True, help="workspace package to start from")
    ap.add_argument("--output", required=True, type=Path)
    args = ap.parse_args()

    crates = reachable(metadata(args.target), args.root)
    without_text = []
    rule = "=" * 78
    parts = [
        "Third-party software in dp-lslviz",
        "",
        "dp-lslviz itself is MIT-licensed (see LICENSE). The release contains the",
        f"following {len(crates)} Rust crates, compiled into the executables, under",
        "their own licenses. The official liblsl library and the Microsoft Visual C++",
        "runtime files that may come with it are described in their own files.",
        "",
    ]
    for p in crates:
        files = license_files(p)
        parts += [rule, f"{p['name']} {p['version']}", f"License: {p.get('license') or 'see below'}"]
        if p.get("authors"):
            parts.append("Authors: " + ", ".join(p["authors"]))
        if p.get("repository"):
            parts.append(f"Source: {p['repository']}")
        parts.append(rule)
        if not files:
            without_text.append(p)
            parts += [
                "(The crate ships no license file. Its authors license it under the",
                "expression above; the standard texts are at the end of this file.)",
                "",
            ]
        root = Path(p["manifest_path"]).parent
        for f in files:
            text = f.read_text(encoding="utf-8", errors="replace").strip()
            parts += [f"--- {f.relative_to(root).as_posix()} ---", text, ""]

    # Standard texts for the crates without license files. For "A OR B" one
    # available text is enough; every crate must be covered by at least one.
    needed: set[str] = set()
    for p in without_text:
        ids = spdx_ids(p.get("license") or "")
        have = [i for i in ids if (SPDX_DIR / f"{i}.txt").is_file()]
        if not have:
            sys.exit(f"{p['name']}: no license file and no text for {p.get('license')!r} in {SPDX_DIR}")
        needed.update(have)
    if needed:
        parts += [rule, "Standard license texts (SPDX)", rule, ""]
        for i in sorted(needed):
            parts += [f"--- {i} ---", (SPDX_DIR / f"{i}.txt").read_text(encoding="utf-8").strip(), ""]
    args.output.write_text("\n".join(parts) + "\n", encoding="utf-8", newline="\n")
    print(f"{args.output}: {len(crates)} crates, {len(without_text)} without a license file", file=sys.stderr)
    if without_text:
        names = sorted({p["name"] for p in without_text})
        print("  without a license file (standard texts appended): " + ", ".join(names), file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
