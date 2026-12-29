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

# The short "mm" name can belong to an unrelated tool. Only update or
# remove unchanged files from this prefix. Never execute a candidate binary.
manifest="$APP_DIR/.$APP_ID.sha256"
paths=("$BIN_DST" "$DESKTOP_DST" "$ICON_DST")
digest() {
    sha256sum < "$1" | cut -d' ' -f1
}
if [[ -L "$manifest" || ( -e "$manifest" && ! -f "$manifest" ) ]]; then
    echo "Refusing invalid installation record: $manifest" >&2
    exit 1
fi
owned=()
if [[ -f "$manifest" ]]; then
    mapfile -t owned < "$manifest"
elif [[ "$ACTION" == uninstall ]]; then
    echo "No installation record at $manifest. No files removed." >&2
    exit 1
fi
check_target() {
    local i=$1 path=${paths[$1]}
    [[ -e "$path" || -L "$path" ]] || return 0
    # Repair legacy desktop/icon links without following their targets.
    if [[ "$ACTION" == install && "$i" != 0 && -L "$path" && ! -f "$manifest" ]]; then
        return 0
    fi
    if [[ -L "$path" || ! -f "$path" || -z "${owned[i]:-}" ]] || [[ $(digest "$path") != "${owned[i]}" ]]; then
        echo "Unrecognized or modified file: $path. Back it up and move it before continuing." >&2
        exit 1
    fi
}
for i in "${!paths[@]}"; do check_target "$i"; done

if [[ "$ACTION" == "uninstall" ]]; then
    rm -f -- "${paths[@]}" "$manifest"
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APP_DIR" 2>/dev/null || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$PREFIX/share/icons/hicolor" 2>/dev/null || true
    echo "Removed Minimal Media from $PREFIX"
    exit 0
fi

cd "$ROOT_DIR"

if [[ "$BUILD" -eq 1 ]]; then
    echo "Building release binary (cargo build --release)..."
    cargo build --locked --release --bin "$BIN_NAME" --target-dir "$ROOT_DIR/target"
fi

if [[ ! -f "target/release/$BIN_NAME" ]]; then
    echo "Error: target/release/$BIN_NAME not found. Run without --no-build first." >&2
    exit 1
fi

echo "Installing to $PREFIX..."
# Stage all files before changing any target. The build may have taken
# minutes, so never rely on the earlier ownership check when publishing.
mkdir -p "$BIN_DIR" "$ICON_DIR" "$APP_DIR"
staged=()
backups=()
published=()
cleanup() {
    local i target
    for i in "${published[@]}"; do
        target=${paths[i]}
        # Do not roll back over another program's later replacement.
        if [[ ! -L "$target" && "$target" -ef "${staged[i]}" ]]; then
            if [[ -n "${backups[i]:-}" ]]; then
                mv -fT -- "${backups[i]}" "$target"
            else
                rm -f -- "$target"
            fi
        fi
    done
    rm -f -- "${staged[@]}" "${backups[@]}" "${record:-}"
}
trap cleanup EXIT
for path in "${paths[@]}"; do
    staged+=("$(mktemp "${path%/*}/.$APP_ID.XXXXXX")")
done
install -Tm755 "target/release/$BIN_NAME" "${staged[0]}"
install -Tm644 "data/icons/$APP_ID.svg" "${staged[2]}"
desktop_tmp=${staged[1]}
# Escape the quoted Exec argument first, then desktop-entry string escapes.
# Never interpolate a path into a sed expression.
exec_path=${BIN_DST//\\/\\\\}
exec_path=${exec_path//\"/\\\"}
exec_path=${exec_path//\$/\\\$}
exec_path=${exec_path//\`/\\\`}
exec_path=${exec_path//%/%%}
exec_path=${exec_path//\\/\\\\}
while IFS= read -r line || [[ -n "$line" ]]; do
    if [[ "$line" == 'Exec=mm %f' ]]; then
        printf 'Exec="%s" %%f\n' "$exec_path"
    else
        printf '%s\n' "$line"
    fi
done < "data/$APP_ID.desktop" > "$desktop_tmp"
chmod 644 "$desktop_tmp"
record=$(mktemp "$APP_DIR/.$APP_ID.hash.XXXXXX")
for path in "${staged[@]}"; do digest "$path"; done > "$record"
for i in "${!paths[@]}"; do
    path=${paths[i]}
    if [[ -e "$path" || -L "$path" ]]; then
        check_target "$i"
        ln -PT -- "$path" "${staged[i]}.old"
        backups[i]="${staged[i]}.old"
        # Keep the staged inode as a rollback marker.
        ln -T -- "${staged[i]}" "${staged[i]}.new"
        if ! mv -fT -- "${staged[i]}.new" "$path"; then
            rm -f -- "${staged[i]}.new"
            exit 1
        fi
    else
        # Atomic no-replace, even if another installer creates mm now.
        ln -T -- "${staged[i]}" "$path"
    fi
    published+=("$i")
done
mv -fT -- "$record" "$manifest"
published=()
cleanup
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
