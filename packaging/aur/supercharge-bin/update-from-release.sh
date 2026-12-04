#!/usr/bin/env bash
# Update PKGBUILD and .SRCINFO to a published Supercharge release.
# Usage: update-from-release.sh v1.4.73
set -euo pipefail

TAG="${1:-}"
if [ -z "$TAG" ]; then
  echo "usage: $0 <tag>" >&2
  exit 2
fi
TAG="${TAG#v}"
if [[ ! "$TAG" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-].*)?$ ]]; then
  echo "refusing pkgver '${TAG}'" >&2
  exit 2
fi

REPO="${SUPERCHARGE_GITHUB_REPO:-supercharge-cli/supercharge-releases}"
DIR="$(cd "$(dirname "$0")" && pwd)"
PKGBUILD="$DIR/PKGBUILD"
SRCINFO="$DIR/.SRCINFO"

SUMS="$(mktemp)"
trap 'rm -f "$SUMS"' EXIT
curl -fsSL "https://github.com/${REPO}/releases/download/v${TAG}/SHA256SUMS" -o "$SUMS"

sum_for() {
  local name="$1" hash=""
  hash="$(awk -v f="release/${name}" '$2 == f { print $1; exit }' "$SUMS")"
  if [ -z "$hash" ]; then
    hash="$(awk -v f="$name" '$2 == f { print $1; exit }' "$SUMS")"
  fi
  if [[ ! "$hash" =~ ^[0-9a-f]{64}$ ]]; then
    echo "could not find sha256 for ${name} in SHA256SUMS" >&2
    exit 1
  fi
  printf '%s' "$hash"
}

X86="$(sum_for supercharge-linux-x86_64.xz)"
ARM="$(sum_for supercharge-linux-aarch64.xz)"

tmp="$(mktemp)"
awk -v ver="$TAG" -v x86="$X86" -v arm="$ARM" '
  /^pkgver=/ { print "pkgver=" ver; next }
  /^sha256sums_x86_64=/ { print "sha256sums_x86_64=(\x27" x86 "\x27)"; next }
  /^sha256sums_aarch64=/ { print "sha256sums_aarch64=(\x27" arm "\x27)"; next }
  { print }
' "$PKGBUILD" > "$tmp"
mv "$tmp" "$PKGBUILD"

if command -v makepkg >/dev/null 2>&1; then
  (cd "$DIR" && makepkg --printsrcinfo > "$SRCINFO")
else
  tmp="$(mktemp)"
  awk -v ver="$TAG" -v x86="$X86" -v arm="$ARM" '
    /^\tpkgver = / { print "\tpkgver = " ver; next }
    /^\tsource_x86_64 = / {
      print "\tsource_x86_64 = supercharge-linux-x86_64-" ver ".xz::https://github.com/supercharge-cli/supercharge-releases/releases/download/v" ver "/supercharge-linux-x86_64.xz"
      next
    }
    /^\tsource_aarch64 = / {
      print "\tsource_aarch64 = supercharge-linux-aarch64-" ver ".xz::https://github.com/supercharge-cli/supercharge-releases/releases/download/v" ver "/supercharge-linux-aarch64.xz"
      next
    }
    /^\tsha256sums_x86_64 = / { print "\tsha256sums_x86_64 = " x86; next }
    /^\tsha256sums_aarch64 = / { print "\tsha256sums_aarch64 = " arm; next }
    { print }
  ' "$SRCINFO" > "$tmp"
  mv "$tmp" "$SRCINFO"
fi

echo "updated ${PKGBUILD} and ${SRCINFO} to ${TAG}"
echo "x86_64 xz sha256: ${X86}"
echo "aarch64 xz sha256: ${ARM}"
