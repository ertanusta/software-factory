#!/bin/sh
# Packs a built server and UI into dist/software-factory-<target>.tar.gz.
# Usage: scripts/package.sh <target> [folder with sf-server and sf]
set -eu
cd "$(dirname "$0")/.."
target=$1
bin=${2:-server/target/$target/release}
test -f web/dist/index.html || { echo "build the UI first: cd web && npm run build" >&2; exit 1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
pkg=$tmp/software-factory
mkdir -p "$pkg" dist
cp "$bin/sf-server" "$bin/sf" LICENSE "$pkg/"
cp -R web/dist "$pkg/web"
# Without this, macOS tar adds ._ files
COPYFILE_DISABLE=1 tar -czf "dist/software-factory-$target.tar.gz" -C "$tmp" software-factory
echo "dist/software-factory-$target.tar.gz"
