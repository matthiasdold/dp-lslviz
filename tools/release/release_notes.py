#!/usr/bin/env python3
"""Checks a release tag against the version in Cargo.toml and prints the
release notes for it (the tag's section of CHANGELOG.md).

    python3 tools/release/release_notes.py v0.1.0 > notes.md

- The tag must be `v` + the workspace version (`v0.1.0`), or that plus a
  pre-release suffix (`v0.1.0-rc.1`) for a test build of the same version.
- A real release needs a `## [0.1.0]` section in CHANGELOG.md; a test build
  gets a short note instead.

Exits with an error message if the tag doesn't fit. Python standard library
only; run from the repository root.
"""

import re
import sys
from pathlib import Path


def workspace_version() -> str:
    # A plain pattern instead of tomllib: Ubuntu 22.04's Python 3.10 has no
    # TOML reader. The version is the `version = "…"` line of [workspace.package].
    text = Path("Cargo.toml").read_text(encoding="utf-8")
    section = re.search(r"^\[workspace\.package\]\n(.*?)(?=^\[)", text, re.M | re.S)
    m = section and re.search(r'^version\s*=\s*"([^"]+)"', section.group(1), re.M)
    if not m:
        sys.exit("no version in [workspace.package] of Cargo.toml")
    return m.group(1)


def changelog_section(version: str) -> str | None:
    text = Path("CHANGELOG.md").read_text(encoding="utf-8")
    # From "## [0.1.0]" (optionally " - 2027-01-10") to the next "## [".
    m = re.search(rf"^## \[{re.escape(version)}\][^\n]*\n(.*?)(?=^## \[|\Z)", text, re.M | re.S)
    return m.group(1).strip() if m else None


def main() -> int:
    if len(sys.argv) != 2:
        sys.exit("usage: release_notes.py <tag>")
    tag = sys.argv[1]
    version = workspace_version()
    m = re.fullmatch(rf"v{re.escape(version)}(-[0-9A-Za-z.-]+)?", tag)
    if not m:
        sys.exit(f"tag {tag!r} doesn't match the workspace version {version} (expected v{version})")
    if m.group(1):
        notes = f"Test build {tag} of {version}, not for general use."
    else:
        notes = changelog_section(version)
        if not notes:
            sys.exit(f"CHANGELOG.md has no '## [{version}]' section: add it before tagging")
    print(notes)
    print()
    print("**Install:** see https://matthiasdold.github.io/dp-lslviz/install/windows/ (Windows),")
    print("or the Linux and macOS pages there. `SHA256SUMS` lists the checksums of all files.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
