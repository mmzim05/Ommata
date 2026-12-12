#!/usr/bin/env bash
set -euo pipefail
# Sign a release: write SHA256SUMS for the AppImage and its .zsync file in
# target/appimage and sign it with the release key (minisign), then check the
# signature against release-key.pub, the key the app trusts.
#
#   ./scripts/sign-release.sh            # the version in Cargo.toml
#   OMMATA_RELEASE_KEY=path ./scripts/sign-release.sh
#
# The key is made once with `minisign -G -p release-key.pub -s <secret key>`;
# keep the secret key off GitHub and out of the repo. The default place is
# ~/.local/share/ommata-release/release.key.
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=target/appimage
key=${OMMATA_RELEASE_KEY:-$HOME/.local/share/ommata-release/release.key}
appimage="ommata-$version-x86_64.AppImage"

command -v minisign >/dev/null || { echo "minisign is not installed (pacman -S minisign)" >&2; exit 1; }
[ -f "$key" ] || { echo "no release key at $key" >&2; exit 1; }
[ -f "$out/$appimage" ] || { echo "build $out/$appimage first (scripts/build-appimage.sh)" >&2; exit 1; }

cd "$out"
sha256sum "$appimage" "$appimage.zsync" > SHA256SUMS
rm -f SHA256SUMS.minisig
minisign -S -s "$key" -c "Ommata $version" -m SHA256SUMS -x SHA256SUMS.minisig
cd - >/dev/null
minisign -V -p release-key.pub -m "$out/SHA256SUMS" -x "$out/SHA256SUMS.minisig"
echo
echo "Upload with:"
echo "  gh release upload v$version $out/$appimage $out/$appimage.zsync $out/SHA256SUMS $out/SHA256SUMS.minisig"
