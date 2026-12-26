#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Collects the licences of everything inside our programs, which must go along with them.

    python packaging/licences.py <file to write> <target> <package>...

for example: licences.py out.txt x86_64-unknown-linux-gnu manpack-server
"""

import json
import re
import subprocess
import sys
from pathlib import Path

NAMES = re.compile(r"(licen[sc]e|copying|copyright|notice|ofl|ufl)([-._].*)?$", re.IGNORECASE)
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit
persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""
CODE = {".rs", ".go", ".py", ".c", ".h", ".html", ".json", ".toml", ".yml"}


def shipped(data, roots):
    """Everything the programs are made of: no tools for building or testing."""
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    packages = {p["id"]: p for p in data["packages"]}
    todo = [i for i in data["workspace_members"] if packages[i]["name"] in roots]
    if len(todo) != len(roots):
        sys.exit(f"not all of these are ours: {roots}")
    seen = set()
    while todo:
        at = todo.pop()
        if at in seen:
            continue
        seen.add(at)
        todo += [d["pkg"] for d in nodes[at]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    return sorted((packages[i] for i in seen if packages[i]["source"]), key=lambda p: (p["name"], p["version"]))


def texts(package):
    """Also from the folders below: that is where C libraries and fonts have theirs."""
    folder = Path(package["manifest_path"]).parent
    found = (f for f in folder.rglob("*") if NAMES.match(f.name) and f.suffix.lower() not in CODE and f.is_file())
    return {f.relative_to(folder).as_posix(): f.read_text("utf-8", "replace").strip() for f in sorted(found)}


def main():
    out, target, *roots = sys.argv[1:]
    command = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target]
    data = json.loads(subprocess.run(command, stdout=subprocess.PIPE, check=True).stdout)
    packages = shipped(data, roots)
    own = {p["id"]: texts(p) for p in packages}
    # Some projects put the text into only one of their packages
    project = {}
    for p in packages:
        if own[p["id"]] and p["repository"]:
            project.setdefault(p["repository"], (p["name"], own[p["id"]]))

    lines, without = [], []
    for p in packages:
        lines += ["=" * 80, f"{p['name']} {p['version']}  {p['license']}", p["repository"] or ""]
        if p["authors"]:
            lines.append("Authors: " + ", ".join(p["authors"]))
        found = own[p["id"]]
        if not found and p["repository"] in project:
            name, found = project[p["repository"]]
            lines.append(f"The package has no licence text; this is the one of {name}, from the same project.")
        if not found:
            lines.append("The package has no licence text; the general ones are at the end.")
            without.append(f"{p['name']} ({p['license']})")
        for name, text in found.items():
            lines += ["", f"--- {name}", "", text]
        lines.append("")
    if without:
        everything = (text for found in own.values() for text in found.values())
        apache = next(t for t in everything if t.startswith("Apache License") and "END OF TERMS AND CONDITIONS" in t)
        lines += ["=" * 80, "General texts", "", "--- MIT", "", MIT, "", "--- Apache-2.0", "", apache, ""]
    Path(out).parent.mkdir(parents=True, exist_ok=True)
    Path(out).write_text("\n".join(lines), "utf-8", newline="\n")
    print(f"{out}: {len(packages)} packages. No licence text in: {', '.join(without) or 'none'}")


main()
