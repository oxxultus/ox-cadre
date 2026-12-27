#!/bin/bash
set -euo pipefail

app=${1:?Usage: bash scripts/cadre-mac-release.sh /path/to/Cadre.app /new/release/directory}
out=${2:?Provide a new output directory}
plist="$app/Contents/Info.plist"
feed="$app/Contents/Resources/app-update.yml"
version=$(plutil -extract CFBundleShortVersionString raw "$plist")
[[ $(basename "$app") == Cadre.app && "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
[[ $(plutil -extract CFBundleIdentifier raw "$plist") == com.oxxultus.cadre.rust ]]
[[ $(lipo -archs "$app/Contents/MacOS/Cadre") == arm64 ]]
[[ $(lipo -archs "$app/Contents/Resources/cadre-server") == arm64 ]]
grep -qx 'provider: github' "$feed"
grep -qx 'owner: oxxultus' "$feed"
grep -qx 'repo: ox-cadre' "$feed"
web="$app/Contents/Resources/app.asar.unpacked/cadre-desktop/web/dist"
[[ -f "$web/index.html" && -d "$web/assets" ]]
restricted=$(find "$web" \( -type f ! -perm -0444 -o -type d ! -perm -0555 \) -print -quit)
if [[ -n "$restricted" ]]; then
  echo "Bundled web assets must be readable by all Mac users ($restricted)" >&2
  exit 1
fi
codesign --verify --deep --strict "$app"
xcrun stapler validate "$app"
server_version=$("$app/Contents/Resources/cadre-server" --version)
if [[ "$server_version" != "cadre $version" ]]; then
  echo "Version mismatch between Cadre.app ($version) and bundled server ($server_version)" >&2
  exit 1
fi

# Hash the final stapled archive, never the ZIP sent for notarization.
mkdir "$out"
zip=Cadre-mac-arm64.zip
ditto -c -k --keepParent "$app" "$out/$zip"
cd "$out"
sha512=$(openssl dgst -sha512 -binary "$zip" | openssl base64 -A)
cat > latest-mac.yml <<EOF
version: $version
files:
  - url: $zip
    sha512: $sha512
    size: $(stat -f %z "$zip")
path: $zip
sha512: $sha512
releaseDate: '$(date -u +%Y-%m-%dT%H:%M:%S.000Z)'
EOF
shasum -a 256 "$zip" latest-mac.yml > SHA256SUMS
shasum -a 256 -c SHA256SUMS
