#!/usr/bin/env bash
# Write Casks/kurocat-mac.rb in a local checkout of the Homebrew tap for a published release.
#
#   scripts/update-homebrew-cask.sh <version> [tap-dir]
#
#   <version>  release version without the "v", e.g. 5.2.0 (the GitHub release must be published)
#   [tap-dir]  checkout of github.com/jianda1013/homebrew-tap (default: ../homebrew-tap)
#
# Downloads the release DMG, computes its SHA-256, renders packaging/homebrew/kurocat-mac.rb.template
# into <tap-dir>/Casks/kurocat-mac.rb and prints the git commands to publish it.
set -euo pipefail

usage() {
  sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
  exit 1
}

[[ $# -ge 1 && $# -le 2 ]] || usage
version="${1#v}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "error: version must look like 5.2.0" >&2; exit 1; }

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
tap_dir="${2:-$repo_root/../homebrew-tap}"
template="$repo_root/packaging/homebrew/kurocat-mac.rb.template"
[[ -d "$tap_dir" ]] || { echo "error: tap checkout not found: $tap_dir" >&2; exit 1; }

url="https://github.com/jianda1013/KuroCat/releases/download/v${version}/KuroCat-Mac-v${version}-macos-universal.dmg"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $url"
curl -fL --proto '=https' --proto-redir '=https' -o "$tmp/app.dmg" "$url" ||
  { echo "error: download failed (is the v${version} release published?)" >&2; exit 1; }
sha="$(shasum -a 256 "$tmp/app.dmg" | awk '{print $1}')"
echo "SHA-256: $sha"

mkdir -p "$tap_dir/Casks"
sed -e "s/@VERSION@/${version}/" -e "s/@SHA256@/${sha}/" "$template" > "$tap_dir/Casks/kurocat-mac.rb"
echo "Wrote $tap_dir/Casks/kurocat-mac.rb"
echo
echo "Publish it with:"
echo "  cd \"$tap_dir\" && git add Casks/kurocat-mac.rb && git commit -m \"kurocat-mac ${version}\" && git push"
