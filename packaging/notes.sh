#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Prints what CHANGELOG.md says about a version: notes.sh 0.3.1
set -euo pipefail
cd "$(dirname "$0")/.."
notes=$(awk -v version="$1" '/^## /{ found = $2 == version; next } found' CHANGELOG.md)
if [ -z "$notes" ]; then
    echo "CHANGELOG.md says nothing about $1" >&2
    exit 1
fi
echo "$notes"
