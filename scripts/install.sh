#!/usr/bin/env bash
set -euo pipefail

APP_ID="app.minimalmedia.viewer"
BIN_NAME="mm"

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"
BUILD=1
SET_DEFAULT_MIME=1
ACTION="install"

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Build and install Minimal Media along with its icon, .desktop entry, and MIME associations.

Options:
  --prefix <DIR>   Installation prefix (default: \$HOME/.local)
  --system         Install system-wide under /usr/local (requires root/sudo)
  --no-build       Skip 'cargo build --release' and install existing target/release/$BIN_NAME
  --no-mime        Do not register Minimal Media as the default handler via xdg-mime
  --uninstall      Remove installed binary, icon, and .desktop entry from PREFIX
  -h, --help       Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            PREFIX="$2"
            shift 2
            ;;
        --system)
            PREFIX="/usr/local"
            shift
            ;;
        --no-build)
            BUILD=0
            shift
            ;;
        --no-mime)
            SET_DEFAULT_MIME=0
            shift
            ;;
        --uninstall)
            ACTION="uninstall"
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
done

if [[ -z "$PREFIX" || "$PREFIX" == *[[:cntrl:]]* ]]; then
    echo "Invalid installation prefix" >&2
    exit 1
fi
[[ "$PREFIX" == /* ]] || PREFIX="$PWD/$PREFIX"
BIN_DIR="$PREFIX/bin"
APP_DIR="$PREFIX/share/applications"
ICON_DIR="$PREFIX/share/icons/hicolor/scalable/apps"
DESKTOP_DST="$APP_DIR/$APP_ID.desktop"
ICON_DST="$ICON_DIR/$APP_ID.svg"
BIN_DST="$BIN_DIR/$BIN_NAME"

if [[ "$ACTION" == "uninstall" ]]; then
    rm -f "$BIN_DST" "$DESKTOP_DST" "$ICON_DST"
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APP_DIR" 2>/dev/null || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$PREFIX/share/icons/hicolor" 2>/dev/null || true
    echo "Removed Minimal Media from $PREFIX"
    exit 0
fi

cd "$ROOT_DIR"

if [[ "$BUILD" -eq 1 ]]; then
    echo "Building release binary (cargo build --release)..."
    cargo build --release
fi

if [[ ! -f "target/release/$BIN_NAME" ]]; then
    echo "Error: target/release/$BIN_NAME not found. Run without --no-build first." >&2
    exit 1
fi

echo "Installing to $PREFIX..."
install -DTm755 "target/release/$BIN_NAME" "$BIN_DST"
install -DTm644 "data/icons/$APP_ID.svg" "$ICON_DST"

mkdir -p "$APP_DIR"
# Escape the quoted Exec argument first, then desktop-entry string escapes.
# Never interpolate a path into a sed expression.
exec_path=${BIN_DST//\\/\\\\}
exec_path=${exec_path//\"/\\\"}
exec_path=${exec_path//\$/\\\$}
exec_path=${exec_path//\`/\\\`}
exec_path=${exec_path//%/%%}
exec_path=${exec_path//\\/\\\\}
desktop_tmp=$(mktemp "$APP_DIR/.$APP_ID.XXXXXX")
trap 'rm -f "$desktop_tmp"' EXIT
while IFS= read -r line || [[ -n "$line" ]]; do
    if [[ "$line" == 'Exec=mm %f' ]]; then
        printf 'Exec="%s" %%f\n' "$exec_path"
    else
        printf '%s\n' "$line"
    fi
done < "data/$APP_ID.desktop" > "$desktop_tmp"
chmod 644 "$desktop_tmp"
mv -fT "$desktop_tmp" "$DESKTOP_DST"
trap - EXIT

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" 2>/dev/null || true
fi

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$PREFIX/share/icons/hicolor" 2>/dev/null || true
fi

if [[ "$SET_DEFAULT_MIME" -eq 1 ]] && command -v xdg-mime >/dev/null 2>&1; then
    echo "Setting Minimal Media as default handler for supported media MIME types..."
    mapfile -t MIME_TYPES < <(grep '^MimeType=' "data/$APP_ID.desktop" | cut -d= -f2 | tr ';' '\n' | sed '/^$/d')
    if [[ ${#MIME_TYPES[@]} -gt 0 ]]; then
        xdg-mime default "$APP_ID.desktop" "${MIME_TYPES[@]}"
    fi
fi

echo "Done! Installed $BIN_DST"
