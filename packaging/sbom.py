#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Lists every library inside one of our programs as a CycloneDX SBOM. Needs cargo-cyclonedx.

    python packaging/sbom.py <file to write> <target> <package>
"""

import json
import subprocess
import sys
from pathlib import Path

out, target, package = sys.argv[1:]
name = "sbom-of-this-build"
crates = Path(__file__).resolve().parent.parent / "crates"
command = ["cargo", "cyclonedx", "--format", "json", "--spec-version", "1.6", "--target", target, "--no-build-deps"]
try:
    # It writes one file into the folder of every crate of the workspace
    subprocess.run([*command, "--override-filename", name], check=True, cwd=crates.parent)
    text = (crates / package / f"{name}.json").read_text(encoding="utf-8")
finally:
    for file in crates.glob(f"*/{name}.json"):
        file.unlink()
sbom = json.loads(text)
if sbom["metadata"]["component"]["name"] != package or not sbom["components"]:
    sys.exit(f"this is not the list of {package}")
Path(out).write_text(text, encoding="utf-8")
print(f"{package}: {len(sbom['components'])} libraries")
