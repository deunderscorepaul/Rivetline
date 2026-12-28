#!/usr/bin/env bash
# Write a release's static update feed `latest.json` for Rivetline's auto-updater (`crates/wt-updater`).
#
# Usage: packaging/build-latest-json.sh <dir>
#
# <dir> must contain:
#   - SHA256SUMS.txt (`<sha256>  <filename>` lines)
#   - assets.txt (`<filename> <bytes>` lines, excluding SHA256SUMS.txt*, latest.json)
#
# Required env: VERSION, TAG, REPO (owner/name)
# Optional env: PRERELEASE (true|false, default false), DISPLAY_NAME (default Rivetline),
#               NOTES_FILE (path to markdown release notes), PUB_DATE (ISO-8601 UTC).
set -euo pipefail

dir="${1:?usage: build-latest-json.sh <dir>}"
: "${VERSION:?VERSION is not set}"
: "${TAG:?TAG is not set}"
: "${REPO:?REPO is not set}"

DISPLAY_NAME="${DISPLAY_NAME:-Rivetline}"
PRERELEASE="${PRERELEASE:-false}"
case "$PRERELEASE" in true | false) ;; *) echo "error: PRERELEASE must be true or false" >&2; exit 1 ;; esac
PUB_DATE="${PUB_DATE:-$(date -u +%Y-%m-%dT%H:%M:%SZ)}"

REPO="${REPO#https://github.com/}"
REPO="${REPO%/}"

notes=""
if [ -n "${NOTES_FILE:-}" ] && [ -f "$NOTES_FILE" ]; then
  notes="$(cat -- "$NOTES_FILE")"
fi

cd "$dir"
rm -f latest.json latest.json.new
jq -n \
  --arg version "$VERSION" \
  --arg name "$DISPLAY_NAME v$VERSION" \
  --arg date "$PUB_DATE" \
  --arg tag "$TAG" \
  --arg notes "$notes" \
  --argjson pre "$PRERELEASE" '{
    version: $version,
    name: $name,
    pub_date: $date,
    notes: $notes,
    releases: [{
      tag: $tag,
      name: $name,
      notes: $notes,
      date: $date,
      prerelease: $pre,
      assets: []
    }]
  }' > latest.json

while read -r f size; do
  [ -n "$f" ] || continue
  sha="$(awk -v name="$f" '$2 == name || $2 == "*" name { print $1; exit }' SHA256SUMS.txt)"
  [ -n "$sha" ] || { echo "::error::no checksum found for $f" >&2; exit 1; }
  jq \
    --arg name "$f" \
    --arg url "https://github.com/$REPO/releases/download/$TAG/$f" \
    --arg sha "$sha" \
    --argjson size "$size" \
    '.releases[0].assets += [{name: $name, url: $url, size: $size, sha256: $sha}]' \
    latest.json > latest.json.new
  mv -f latest.json.new latest.json
done < assets.txt

jq -e '.version != "" and (.releases[0].assets | length) > 0' latest.json >/dev/null
echo "Generated latest.json:"
jq -r '.releases[0].assets[] | "  \(.name) (\(.size) bytes) \(.sha256)"' latest.json
