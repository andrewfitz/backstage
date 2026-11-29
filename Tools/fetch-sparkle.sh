#!/bin/bash
# Downloads the pinned Sparkle release (in-app updates for Backstage.app) into .build/sparkle and
# prints its directory. Checked against its SHA-256; reused once downloaded.
set -euo pipefail
VERSION=2.10.1
SHA256=1a856d2a9edb8e628de88121d7be04cf0e2167f8641650b78fca00b14244cf27
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIR="$ROOT/.build/sparkle-$VERSION"
if [[ ! -d "$DIR/Sparkle.framework" ]]; then
    TMP="$(mktemp -d "${TMPDIR:-/tmp}/sparkle.XXXXXX")"
    trap 'rm -rf "$TMP"' EXIT
    curl -fsSL -o "$TMP/sparkle.tar.xz" "https://github.com/sparkle-project/Sparkle/releases/download/$VERSION/Sparkle-$VERSION.tar.xz"
    echo "$SHA256  $TMP/sparkle.tar.xz" | shasum -a 256 -c - > /dev/null
    mkdir -p "$TMP/x"
    tar -xf "$TMP/sparkle.tar.xz" -C "$TMP/x"
    mkdir -p "$(dirname "$DIR")"
    mv "$TMP/x" "$DIR"
fi
echo "$DIR"
