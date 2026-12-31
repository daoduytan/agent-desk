#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

DEFAULT_UPDATE_REPO="daoduytan/agent-desk"
SKIP_WEB=0
AUTO_QUIT=1
AUTO_LAUNCH=1
REPO="${AGENT_DESK_UPDATE_REPO-$DEFAULT_UPDATE_REPO}"
INSTALL_TARGET="/Applications/Agent Desk.app"
APP_BIN_PATTERN="${INSTALL_TARGET}/Contents/MacOS/agent-desk"

usage() {
    cat <<'EOF'
Usage: scripts/install-local.sh [options]

Build Agent Desk locally (without git/tag/DMG/ZIP) and atomically install it
into /Applications/Agent Desk.app.

Options:
  --skip-web    Skip npm run build in web/ (requires existing web/dist/index.html)
  --no-quit     Fail if Agent Desk is running instead of quitting it first
  --no-launch   Do not reopen /Applications/Agent Desk.app after installing
  -h, --help    Show this help message

Optional environment variables:
  AGENT_DESK_UPDATE_REPO  GitHub slug embedded for future remote updates (default: daoduytan/agent-desk)
  CODESIGN_IDENTITY       Developer ID Application identity (default: ad-hoc signing)
  BUILD_NUMBER            Override CFBundleVersion (defaults to Cargo workspace version)
  ALLOW_NON_ARM64=1       Allow running on non-arm64 hosts
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-web)
            SKIP_WEB=1
            shift
            ;;
        --no-quit)
            AUTO_QUIT=0
            shift
            ;;
        --no-launch)
            AUTO_LAUNCH=0
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown option '$1'" >&2
            usage >&2
            exit 1
            ;;
    esac
done

HOST_ARCH="$(uname -m)"
if [[ "$HOST_ARCH" != "arm64" && "${ALLOW_NON_ARM64:-0}" != "1" ]]; then
    echo "error: Agent Desk targets Apple Silicon (arm64); detected '$HOST_ARCH' (set ALLOW_NON_ARM64=1 to override)." >&2
    exit 1
fi

is_app_running() {
    pgrep -f "$APP_BIN_PATTERN" >/dev/null 2>&1
}

wait_for_exit() {
    local max_checks="$1"
    local i=0
    while is_app_running; do
        if [[ "$i" -ge "$max_checks" ]]; then
            return 1
        fi
        sleep 0.25
        i=$((i + 1))
    done
    return 0
}

if [[ "$AUTO_QUIT" -eq 0 ]] && is_app_running; then
    echo "error: Agent Desk is currently running from $INSTALL_TARGET. Quit it first or drop --no-quit." >&2
    exit 1
fi

VERSION="$(/usr/bin/python3 - "$REPO_ROOT/Cargo.toml" <<'PY'
import re
import sys

in_section = False
with open(sys.argv[1], "r", encoding="utf-8") as f:
    for raw in f:
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            in_section = (line == "[workspace.package]")
            continue
        if in_section:
            m = re.match(r'^version\s*=\s*"([^"]+)"\s*(?:#.*)?$', line)
            if m:
                print(m.group(1))
                sys.exit(0)

sys.stderr.write("error: failed to read [workspace.package] version from Cargo.toml\n")
sys.exit(1)
PY
)"

if [[ "$SKIP_WEB" -eq 0 ]]; then
    if [[ ! -d "$REPO_ROOT/web/node_modules" ]]; then
        echo "==> Installing web dependencies (npm ci)..."
        (cd "$REPO_ROOT/web" && npm ci)
    fi
    echo "==> Building mobile PWA (web/dist)..."
    (cd "$REPO_ROOT/web" && npm run build)
fi

if [[ ! -f "$REPO_ROOT/web/dist/index.html" ]]; then
    echo "error: missing $REPO_ROOT/web/dist/index.html (build web/ or drop --skip-web)." >&2
    exit 1
fi

CARGO_ENV=("AGENT_DESK_BUNDLE_BUILD=1")
if [[ -n "$REPO" ]]; then
    CARGO_ENV+=("AGENT_DESK_UPDATE_REPO=$REPO")
fi
if [[ -z "${DEVELOPER_DIR:-}" ]]; then
    XCODE_PATH="$(xcode-select -p 2>/dev/null || true)"
    if [[ "$XCODE_PATH" == *"CommandLineTools"* && -d "/Applications/Xcode.app/Contents/Developer" ]]; then
        CARGO_ENV+=("DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer")
    fi
fi

echo "==> Building release binary (agent-desk v${VERSION})..."
(cd "$REPO_ROOT" && env "${CARGO_ENV[@]}" cargo build --release --bin agent-desk)

RELEASE_BIN="$REPO_ROOT/target/release/agent-desk"
if [[ ! -x "$RELEASE_BIN" ]]; then
    echo "error: release binary not found at $RELEASE_BIN" >&2
    exit 1
fi

WORKDIR="$(mktemp -d)"
trap 'rm -rf "$WORKDIR"' EXIT

echo "==> Generating AppIcon.icns..."
BASE_PNG="$WORKDIR/icon-1024.png"
ICONSET_DIR="$WORKDIR/AppIcon.iconset"
ICNS_PATH="$WORKDIR/AppIcon.icns"
mkdir -p "$ICONSET_DIR"
swift "$REPO_ROOT/packaging/macos/render_icon.swift" "$BASE_PNG"

for spec in \
    "16:icon_16x16.png" \
    "32:icon_16x16@2x.png" \
    "32:icon_32x32.png" \
    "64:icon_32x32@2x.png" \
    "128:icon_128x128.png" \
    "256:icon_128x128@2x.png" \
    "256:icon_256x256.png" \
    "512:icon_256x256@2x.png" \
    "512:icon_512x512.png" \
    "1024:icon_512x512@2x.png"
do
    size="${spec%%:*}"
    name="${spec#*:}"
    sips -z "$size" "$size" "$BASE_PNG" --out "$ICONSET_DIR/$name" >/dev/null
done
iconutil -c icns "$ICONSET_DIR" -o "$ICNS_PATH"

APP_BUNDLE="$WORKDIR/Agent Desk.app"
echo "==> Assembling Agent Desk.app (v${VERSION})..."
mkdir -p "$APP_BUNDLE/Contents/MacOS" "$APP_BUNDLE/Contents/Resources"
cp "$RELEASE_BIN" "$APP_BUNDLE/Contents/MacOS/agent-desk"
chmod 755 "$APP_BUNDLE/Contents/MacOS/agent-desk"
cp "$ICNS_PATH" "$APP_BUNDLE/Contents/Resources/AppIcon.icns"
cp "$REPO_ROOT/crates/app/assets/Info.plist" "$APP_BUNDLE/Contents/Info.plist"

BUNDLE_VERSION="${BUILD_NUMBER:-$VERSION}"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$APP_BUNDLE/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $BUNDLE_VERSION" "$APP_BUNDLE/Contents/Info.plist"

if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
    echo "==> Signing Agent Desk.app with identity: $CODESIGN_IDENTITY"
    codesign --force --deep --options runtime \
        --entitlements "$REPO_ROOT/packaging/macos/entitlements.plist" \
        --timestamp --sign "$CODESIGN_IDENTITY" "$APP_BUNDLE"
else
    echo "==> Ad-hoc signing Agent Desk.app..."
    codesign --force --deep --sign - "$APP_BUNDLE"
fi
codesign --verify --deep --strict "$APP_BUNDLE"

if is_app_running; then
    if [[ "$AUTO_QUIT" -eq 0 ]]; then
        echo "error: Agent Desk started running from $INSTALL_TARGET while building. Quit it and retry." >&2
        exit 1
    fi
    echo "==> Quitting running Agent Desk..."
    osascript -e 'tell application "Agent Desk" to quit' >/dev/null 2>&1 || true
    if ! wait_for_exit 20; then
        pkill -TERM -f "$APP_BIN_PATTERN" >/dev/null 2>&1 || true
        if ! wait_for_exit 20; then
            echo "error: failed to stop running Agent Desk at $INSTALL_TARGET." >&2
            exit 1
        fi
    fi
fi

echo "==> Installing atomically into $INSTALL_TARGET..."
INSTALL_STAGE="/Applications/.Agent Desk.app.staging.$$"
INSTALL_BACKUP="/Applications/.Agent Desk.app.backup.$$"
rm -rf "$INSTALL_STAGE" "$INSTALL_BACKUP"
ditto "$APP_BUNDLE" "$INSTALL_STAGE"
if [[ -e "$INSTALL_TARGET" ]]; then
    mv "$INSTALL_TARGET" "$INSTALL_BACKUP"
fi
if mv "$INSTALL_STAGE" "$INSTALL_TARGET"; then
    rm -rf "$INSTALL_BACKUP"
else
    if [[ -e "$INSTALL_BACKUP" && ! -e "$INSTALL_TARGET" ]]; then
        mv "$INSTALL_BACKUP" "$INSTALL_TARGET" || true
    fi
    rm -rf "$INSTALL_STAGE"
    echo "error: failed to install Agent Desk.app into /Applications" >&2
    exit 1
fi

echo "==> Installed Agent Desk v${VERSION} at $INSTALL_TARGET"

if [[ "$AUTO_LAUNCH" -eq 1 ]]; then
    echo "==> Launching Agent Desk..."
    open "$INSTALL_TARGET"
fi
