#!/usr/bin/env bash
# Build the local subscription-chain edition using the matching installed release's
# signed QEMU, Chromium, guest payloads and Xray. All mutable account state is dev.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
base="/Applications/Claude Manager.app"
out="${1:-$root/target/experience/Claude Manager Dev.app}"
[[ ! -e "$out" && "$out" == *.app ]] || { echo "Choose an unused .app destination." >&2; exit 1; }
version="$(node -p "require('./apps/desktop/package.json').version")"
[[ "$(plutil -extract CFBundleShortVersionString raw -o - "$base/Contents/Info.plist")" == "$version" ]] || { echo "The installed runtime must match $version." >&2; exit 1; }
codesign --verify --deep --strict "$base"
export CARGO_PROFILE_DEV_DEBUG=0
export CM_BUILD_SERVER_URL=https://cmc.moe
export CM_BUILD_SERVER_KEYS='6be8e7d44e460d40 CtmvNucyGnDCg5nzks5RQmM1e-PsIuKnz0XcbQ0gj_k'
unset CM_BUILD_UPDATE_REPO CM_BUILD_RELEASE_KEYS
export TAURI_CONFIG='{"identifier":"dev.zoe.claude-manager.dev","productName":"Claude Manager Dev","app":{"security":{"csp":{"frame-src":"https://cmc.moe"}}}}'
(cd apps/desktop && pnpm install --frozen-lockfile && pnpm build)
cargo build --locked -p cm-desktop -p cm-daemon -p cm-cli -p cm-vmhelper -p cm-hostctl --features cm-platform/dev-bundle,tauri/custom-protocol
mkdir -p "$(dirname "$out")"
cp -cR "$base" "$out"
info="$out/Contents/Info.plist"
plutil -replace CFBundleIdentifier -string dev.zoe.claude-manager.dev "$info"
plutil -replace CFBundleName -string "Claude Manager Dev" "$info"
plutil -replace CFBundleDisplayName -string "Claude Manager Dev" "$info"
for program in claude-manager cm-daemon cm cm-vmhelper cm-hostctl; do
    cp "${CARGO_TARGET_DIR:-target}/debug/$program" "$out/Contents/MacOS/$program"
    codesign --force --timestamp=none --sign - "$out/Contents/MacOS/$program"
done
bash scripts/macos/desktop-helper.sh "$out"
codesign --force --timestamp=none --sign - "$out/Contents/Helpers/Claude.app"
codesign --force --timestamp=none --sign - "$out"
codesign --verify --deep --strict "$out"
echo "$out"
