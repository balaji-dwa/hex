#!/bin/bash
# Build a committed local app; snapshot settings/config and replace the local bundle cleanly.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] || {
  echo 'Requires an Apple silicon Mac.' >&2; exit 1;
}
[[ -z $(git status --porcelain) ]] || {
  echo 'Commit your changes before building a reproducible local app.' >&2; exit 1;
}
node scripts/check-install-clean.mjs
: "${HEX_TEAM_ID:?Set HEX_TEAM_ID to your Developer ID signing team}"
. scripts/macos-signing.sh
hex_codesign_identity "$HEX_TEAM_ID" >/dev/null
commit=$(git rev-parse --short=12 HEAD)
destination='/Applications/Hex Local.app'
if [[ -e "$destination" || -L "$destination" ]]; then
  [[ ! -L "$destination" ]]
  codesign --verify --deep --strict "$destination"
  signature=$(codesign -dv --verbose=4 "$destination" 2>&1)
  [[ "$signature" == *"TeamIdentifier=$HEX_TEAM_ID"* ]] || {
    echo 'Existing Hex Local.app belongs to another signing team; leaving it intact.' >&2; exit 1;
  }
fi
# These select distribution or isolated test builds instead of our local app.
unset HEX_TEST_BUILD HEX_RELEASE_UNSIGNED HEX_BUILD_CHANNEL HEX_VERSION HEX_BUILD_NUMBER
unset HEX_APP_NAME HEX_UPDATE_TEAM_ID HEX_RELEASE_ORIGIN HEX_RELEASE_DOWNLOAD_URL
unset HEX_DEV_NOTES_URL HEX_DEV_NOTES_PAGE HEX_RELEASE_CF_ACCESS_CLIENT_ID HEX_RELEASE_CF_ACCESS_CLIENT_SECRET
unset HEX_APPLICATION_SUPPORT_DIR CARGO_TARGET_DIR
export HEX_LOCAL_BUILD=1 HEX_COMMIT="$commit"
scripts/test-app-identity.sh
scripts/check labs:: dev_build:: updater:: app_paths::
bundle=$(scripts/build-app.sh)
version=$(hex_version "$PWD")
scripts/validate-app.sh "$bundle" Hex.app "$version" "$(hex_build_number "$version")"
temporary=$(mktemp -d)
trap 'rm -rf "$temporary"' EXIT
binary="$bundle/Contents/MacOS/hex"
[[ $("$binary" --version) == "hex $version" ]]
HEX_APPLICATION_SUPPORT_DIR="$temporary/data" "$binary" history --json > "$temporary/history.json"
python3 -c 'import json,sys; assert json.load(open(sys.argv[1]))["entries"] == []' "$temporary/history.json"
staging=$(mktemp -d /Applications/.Hex-Local-install.XXXXXX)
trap 'rm -rf "$temporary" "$staging"' EXIT
ditto "$bundle" "$staging/Hex.app"
codesign --verify --deep --strict "$staging/Hex.app"
# A refused quit (for example, an active recording) aborts installation.
# Fall back to the installed bundle's CLI if the control protocol version changed.
control_bin=""
if "$binary" status --json > "$temporary/status.json" 2>/dev/null; then
  control_bin="$binary"
elif [[ -x "$destination/Contents/MacOS/hex" ]] && "$destination/Contents/MacOS/hex" status --json > "$temporary/status.json" 2>/dev/null; then
  control_bin="$destination/Contents/MacOS/hex"
fi
if [[ -n "$control_bin" ]]; then
  pid=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["pid"])' "$temporary/status.json")
  "$control_bin" quit
  for ((attempt=0; attempt<30; attempt++)); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 1
  done
  if kill -0 "$pid" 2>/dev/null; then
    echo 'Hex has not stopped; leaving all installed apps intact.' >&2; exit 1
  fi
fi
# Snapshot settings and config while Hex is stopped, without piling up old .app bundles.
backup="$HOME/Library/Application Support/Hex Local Backups/$(date +%Y%m%d-%H%M%S)-$commit"
mkdir -p "$backup"
if [[ -f "$HOME/Library/Application Support/hex/settings.json" ]]; then
  cp -p "$HOME/Library/Application Support/hex/settings.json" "$backup/settings.json"
fi
if [[ -d "$HOME/.config/hex" ]]; then
  ditto "$HOME/.config/hex" "$backup/config"
fi
if [[ -e "$destination" ]]; then
  mv "$destination" "$staging/previous.app"
fi
if ! mv "$staging/Hex.app" "$destination"; then
  [[ ! -e "$staging/previous.app" ]] || mv "$staging/previous.app" "$destination"
  exit 1
fi
'/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister' -f "$destination"
open -na "$destination"
printf 'Installed: %s\nSettings backup: %s\n' "$destination" "$backup"
