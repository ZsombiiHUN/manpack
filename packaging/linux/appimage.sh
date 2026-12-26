#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Packs target/release/manpack as an AppImage that updates itself, into target/appimage. Needs the
# .NET SDK, Python and squashfs-tools.
#
# Build on the oldest Linux that it should run on: a program needs a C library at least as new as the one it was built
# with. The list of files, releases.linux.json, must still be signed; release.ps1 does that.
set -euo pipefail
cd "$(dirname "$0")/../.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
out=target/appimage
rm -rf target/appimage-files "$out"
mkdir -p target/appimage-files "$out"
install -m 755 target/release/manpack target/appimage-files/manpack
install -m 644 LICENSE target/appimage-files/LICENSE.txt
python3 packaging/licences.py target/appimage-files/THIRD-PARTY-LICENSES.txt x86_64-unknown-linux-gnu manpack
dotnet tool restore
dotnet vpk pack --packId Manpack --packVersion "$version" --packDir target/appimage-files --mainExe manpack \
    --packTitle Manpack --packAuthors "Manpack contributors" --icon crates/manpack/assets/icon.png \
    --categories "Network;AudioVideo" --outputDir "$out"
ls -l "$out"
