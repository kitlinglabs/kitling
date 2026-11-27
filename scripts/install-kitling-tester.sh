#!/usr/bin/env bash
set -euo pipefail

# This installer is intentionally for Kitling tester releases only. Those
# releases are not signed or notarized with an Apple Developer certificate.
repository="${KITLING_REPOSITORY:-kitling/releases}"
release_url="https://github.com/${repository}/releases/latest/download"

case "$(uname -m)" in
  arm64) architecture="ARM64" ;;
  x86_64) architecture="X64" ;;
  *)
    echo "Unsupported macOS architecture: $(uname -m)" >&2
    exit 1
    ;;
esac

asset="Kitling-macos-${architecture}.zip"
temporary_directory="$(mktemp -d)"
archive="${temporary_directory}/${asset}"
checksum="${temporary_directory}/${asset}.sha256"
app="${temporary_directory}/Kitling.app"
install_directory="/Applications"
if [[ ! -w "$install_directory" ]]; then
  install_directory="${HOME}/Applications"
  mkdir -p "$install_directory"
fi
destination="${install_directory}/Kitling.app"

cleanup() {
  rm -rf "$temporary_directory"
}
trap cleanup EXIT

echo "Downloading Kitling tester release for ${architecture}..."
curl --fail --location --show-error --silent \
  "${release_url}/${asset}" \
  --output "$archive"
curl --fail --location --show-error --silent \
  "${release_url}/${asset}.sha256" \
  --output "$checksum"
(
  cd "$temporary_directory"
  shasum -a 256 -c "${asset}.sha256"
)

echo "Extracting Kitling..."
ditto -x -k "$archive" "$temporary_directory"
test -d "$app"

cat <<'NOTICE'

This is an unsigned and unnotarized tester build.
macOS normally blocks applications downloaded from the internet when they
do not have an Apple Developer signature. The next step removes that
download quarantine from this Kitling build and opens it.

Only continue if you trust the GitHub repository and release you downloaded.
NOTICE

read -r -p "Install and open Kitling? [y/N] " confirmation
if [[ ! "$confirmation" =~ ^[Yy]$ ]]; then
  echo "Cancelled."
  exit 0
fi

if [[ -d "$destination" ]]; then
  echo "Updating $destination"
fi

ditto "$app" "$destination"
xattr -dr com.apple.quarantine "$destination" 2>/dev/null || true
open "$destination"

echo "Kitling was installed at $destination and opened."
