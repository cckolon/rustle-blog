#!/usr/bin/env bash
# Prints the version to release, as `key=value` lines for GITHUB_OUTPUT.
#
#   next-version.sh patch|minor|major
#
# If the version in Cargo.toml has no tag yet, it is released unchanged.
# Otherwise the requested part is increased.
set -euo pipefail

bump="${1:?usage: next-version.sh patch|minor|major}"
current="$(sed -n 's/^version = "\([0-9]*\.[0-9]*\.[0-9]*\)"$/\1/p' Cargo.toml | head -n 1)"
if [ -z "$current" ]; then
  echo "could not read a MAJOR.MINOR.PATCH version from Cargo.toml" >&2
  exit 1
fi

if [ -z "$(git ls-remote --tags origin "refs/tags/v$current")" ]; then
  echo "version=$current"
  echo "tag=v$current"
  echo "bumped=false"
  exit 0
fi

IFS=. read -r major minor patch <<< "$current"
case "$bump" in
  major) major=$((major + 1)); minor=0; patch=0 ;;
  minor) minor=$((minor + 1)); patch=0 ;;
  patch) patch=$((patch + 1)) ;;
  *) echo "unknown bump: $bump" >&2; exit 1 ;;
esac

next="$major.$minor.$patch"
if [ -n "$(git ls-remote --tags origin "refs/tags/v$next")" ]; then
  echo "tag v$next already exists" >&2
  exit 1
fi
echo "version=$next"
echo "tag=v$next"
echo "bumped=true"
