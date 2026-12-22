#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

DEFAULT_UPDATE_REPO="daoduytan/agent-desk"
DO_INSTALL=0
SKIP_WEB=0
REPO="${AGENT_DESK_UPDATE_REPO-$DEFAULT_UPDATE_REPO}"
NOTES=""
NOTES_FILE=""
OUT_DIR="$REPO_ROOT/dist"

usage() {
    cat <<'EOF'
Usage: scripts/package-macos.sh [options]

Build and package Agent Desk for macOS Apple Silicon (arm64):
  - dist/Agent Desk.app
  - dist/Agent-Desk-<version>-arm64.dmg
  - dist/Agent-Desk-<version>-arm64.zip
  - dist/latest.json

Options:
  --install            Atomically install built Agent Desk.app into /Applications
  --skip-web           Skip npm build in web/ (requires existing web/dist/index.html)
  --repo <owner/repo>  GitHub Releases repository slug (default: daoduytan/agent-desk, or set AGENT_DESK_UPDATE_REPO)
  --notes <text>       Release notes text for latest.json
  --notes-file <path>  Read release notes for latest.json from a file
  --out-dir <path>     Output directory (default: <repo>/dist)
  -h, --help           Show this help message

Optional environment variables:
  CODESIGN_IDENTITY    Developer ID Application identity for hardened runtime signing
  NOTARYTOOL_PROFILE   Keychain profile for xcrun notarytool (requires CODESIGN_IDENTITY)
  BUILD_NUMBER         Override CFBundleVersion (defaults to Cargo workspace version)
  ALLOW_NON_ARM64=1    Allow running on non-arm64 hosts
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --install)
            DO_INSTALL=1
            shift
            ;;
        --skip-web)
            SKIP_WEB=1
            shift
            ;;
        --repo)
            if [[ $# -lt 2 || -z "$2" ]]; then
                echo "error: --repo requires a <owner/repo> argument." >&2
                exit 1
            fi
            REPO="$2"
            shift 2
            ;;
        --notes)
            if [[ $# -lt 2 ]]; then
                echo "error: --notes requires a text argument." >&2
                exit 1
            fi
            NOTES="$2"
            shift 2
            ;;
        --notes-file)
            if [[ $# -lt 2 || -z "$2" ]]; then
                echo "error: --notes-file requires a file path." >&2
                exit 1
            fi
            NOTES_FILE="$2"
            shift 2
            ;;
        --out-dir)
            if [[ $# -lt 2 || -z "$2" ]]; then
                echo "error: --out-dir requires a directory path." >&2
                exit 1
            fi
            OUT_DIR="$2"
            shift 2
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

if [[ -n "$NOTES" && -n "$NOTES_FILE" ]]; then
    echo "error: pass either --notes or --notes-file, not both." >&2
    exit 1
fi

if [[ -n "$NOTES_FILE" && ! -f "$NOTES_FILE" ]]; then
    echo "error: --notes-file not found: $NOTES_FILE" >&2
    exit 1
fi

if [[ -n "$REPO" ]]; then
    if [[ ! "$REPO" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]] || [[ "$REPO" == *"/."* || "$REPO" == "./"* || "$REPO" == *".."* ]]; then
        echo "error: invalid --repo slug '$REPO' (expected owner/repo)." >&2
        exit 1
    fi
fi

HOST_ARCH="$(uname -m)"
if [[ "$HOST_ARCH" != "arm64" && "${ALLOW_NON_ARM64:-0}" != "1" ]]; then
    echo "error: Agent Desk packaging targets Apple Silicon (arm64); detected '$HOST_ARCH' (set ALLOW_NON_ARM64=1 to override)." >&2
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

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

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

APP_BUNDLE="$OUT_DIR/Agent Desk.app"
echo "==> Assembling $APP_BUNDLE..."
rm -rf "$APP_BUNDLE"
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

ZIP_NAME="Agent-Desk-${VERSION}-arm64.zip"
ZIP_PATH="$OUT_DIR/$ZIP_NAME"
rm -f "$ZIP_PATH"
echo "==> Creating $ZIP_NAME..."
ditto -c -k --sequesterRsrc --keepParent "$APP_BUNDLE" "$ZIP_PATH"

SHA256="$(shasum -a 256 "$ZIP_PATH" | awk '{print $1}')"
SIZE_BYTES="$(stat -f%z "$ZIP_PATH")"

DMG_NAME="Agent-Desk-${VERSION}-arm64.dmg"
DMG_PATH="$OUT_DIR/$DMG_NAME"
DMG_STAGING="$WORKDIR/dmg-staging"
mkdir -p "$DMG_STAGING"
ditto "$APP_BUNDLE" "$DMG_STAGING/Agent Desk.app"
ln -s /Applications "$DMG_STAGING/Applications"
cp "$REPO_ROOT/packaging/macos/README-First-Launch.txt" "$DMG_STAGING/README-First-Launch.txt"
rm -f "$DMG_PATH"
echo "==> Creating $DMG_NAME..."
hdiutil create -volname "Agent Desk ${VERSION}" -srcfolder "$DMG_STAGING" -ov -format UDZO "$DMG_PATH"

if [[ -n "${CODESIGN_IDENTITY:-}" && -n "${NOTARYTOOL_PROFILE:-}" ]]; then
    echo "==> Notarizing release archives..."
    xcrun notarytool submit "$ZIP_PATH" --keychain-profile "$NOTARYTOOL_PROFILE" --wait
    xcrun notarytool submit "$DMG_PATH" --keychain-profile "$NOTARYTOOL_PROFILE" --wait
    xcrun stapler staple "$DMG_PATH"
fi

if [[ -z "$REPO" ]]; then
    echo "WARNING: --repo / AGENT_DESK_UPDATE_REPO was not set; using OWNER/REPO placeholder URLs in latest.json." >&2
    MANIFEST_REPO="OWNER/REPO"
else
    MANIFEST_REPO="$REPO"
fi

if [[ -n "$NOTES_FILE" ]]; then
    NOTES_CONTENT="$(cat "$NOTES_FILE")"
elif [[ -n "$NOTES" ]]; then
    NOTES_CONTENT="$NOTES"
else
    NOTES_CONTENT="Agent Desk v${VERSION} for macOS Apple Silicon."
fi

LATEST_JSON_PATH="$OUT_DIR/latest.json"
PUBLISHED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
DOWNLOAD_URL="https://github.com/${MANIFEST_REPO}/releases/download/v${VERSION}/${ZIP_NAME}"
DMG_URL="https://github.com/${MANIFEST_REPO}/releases/download/v${VERSION}/${DMG_NAME}"

MANIFEST_VERSION="$VERSION" \
MANIFEST_TAG="v${VERSION}" \
MANIFEST_PUBLISHED_AT="$PUBLISHED_AT" \
MANIFEST_NOTES="$NOTES_CONTENT" \
MANIFEST_DOWNLOAD_URL="$DOWNLOAD_URL" \
MANIFEST_DMG_URL="$DMG_URL" \
MANIFEST_SHA256="$SHA256" \
MANIFEST_SIZE_BYTES="$SIZE_BYTES" \
MANIFEST_OUT="$LATEST_JSON_PATH" \
/usr/bin/python3 -c '
import json, os

payload = {
    "schema": 1,
    "version": os.environ["MANIFEST_VERSION"],
    "tag": os.environ["MANIFEST_TAG"],
    "arch": "arm64",
    "publishedAt": os.environ["MANIFEST_PUBLISHED_AT"],
    "notes": os.environ["MANIFEST_NOTES"],
    "downloadUrl": os.environ["MANIFEST_DOWNLOAD_URL"],
    "dmgUrl": os.environ["MANIFEST_DMG_URL"],
    "sha256": os.environ["MANIFEST_SHA256"],
    "sizeBytes": int(os.environ["MANIFEST_SIZE_BYTES"]),
}
with open(os.environ["MANIFEST_OUT"], "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, ensure_ascii=False)
    f.write("\n")
'

if [[ "$DO_INSTALL" -eq 1 ]]; then
    INSTALL_TARGET="/Applications/Agent Desk.app"
    if pgrep -f "/Applications/Agent Desk.app/Contents/MacOS/agent-desk" >/dev/null 2>&1; then
        echo "error: Agent Desk is currently running from /Applications/Agent Desk.app. Please quit it first before running --install." >&2
        exit 1
    fi
    echo "==> Installing to $INSTALL_TARGET..."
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
    echo "==> Installed: $INSTALL_TARGET"
fi

echo ""
echo "Packaging complete (v${VERSION}):"
echo "  App bundle : $APP_BUNDLE"
echo "  DMG        : $DMG_PATH"
echo "  Update ZIP : $ZIP_PATH"
echo "  Manifest   : $LATEST_JSON_PATH"
echo "  SHA-256    : $SHA256"
echo "  ZIP size   : $SIZE_BYTES bytes"
echo ""
echo "Sample GitHub Release upload command:"
echo "  gh release create v${VERSION} --repo ${MANIFEST_REPO} --title \"Agent Desk v${VERSION}\" --notes \"Agent Desk v${VERSION} for macOS Apple Silicon\" \\"
echo "    \"$DMG_PATH\" \"$ZIP_PATH\" \"$LATEST_JSON_PATH\""
