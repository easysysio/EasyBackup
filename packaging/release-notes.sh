#!/usr/bin/env bash
# Prints what CHANGELOG.md says about a version, for the notes of its release.
#
#   packaging/release-notes.sh [<version>]
set -euo pipefail
cd "$(dirname "$0")/.."
version="${1:-$(packaging/version.sh)}"

notes="$(awk -v heading="## [$version]" '
  index($0, heading) == 1 { found = 1; next }
  found && (/^## \[/ || /^\[.*\]: /) { exit }
  found { print }
' CHANGELOG.md)"
if [[ -z "${notes//[[:space:]]/}" ]]; then
  echo "CHANGELOG.md says nothing about $version" >&2
  exit 1
fi
printf '%s\n' "$notes" | sed '/./,$!d'
