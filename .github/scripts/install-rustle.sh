#!/usr/bin/env bash
# Downloads a rustle release binary, verifies its checksum, and unpacks it.
#
#   install-rustle.sh <version> <install-dir>
#
# <version> is a release tag such as v0.1.1, or empty for the latest release.
set -euo pipefail

version="${1-}"
dest="${2:?usage: install-rustle.sh <version> <install-dir>}"
repo="https://github.com/cckolon/rustle-blog"
archive="rustle-x86_64-unknown-linux-musl.tar.gz"

if [ "$(uname -s)" != "Linux" ] || [ "$(uname -m)" != "x86_64" ]; then
  echo "rustle release binaries are built for x86_64 Linux only (this is $(uname -s) $(uname -m))" >&2
  exit 1
fi

case "$version" in
  "") base="$repo/releases/latest/download" ;;
  v[0-9]*.[0-9]*.[0-9]*) base="$repo/releases/download/$version" ;;
  *)
    echo "'$version' is not a rustle release tag (expected something like v0.1.1)" >&2
    exit 1
    ;;
esac
# For testing against a local copy of a release.
base="${RUSTLE_DOWNLOAD_BASE:-$base}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
curl -fsSL --retry 3 -o "$work/$archive" "$base/$archive"
curl -fsSL --retry 3 -o "$work/$archive.sha256" "$base/$archive.sha256"
(cd "$work" && sha256sum -c "$archive.sha256")
mkdir -p "$dest"
tar -xzf "$work/$archive" -C "$dest"
"$dest/rustle" --version
