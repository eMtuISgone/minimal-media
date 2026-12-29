#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp" XDG_DATA_HOME="$tmp/.local/share" XDG_CONFIG_HOME="$tmp/.config"
export PREFIX="$tmp/Test Folder" PATH="$tmp/bin:$PATH"
id=app.minimalmedia.viewer
desktop="$PREFIX/share/applications/$id.desktop"
icon="$PREFIX/share/icons/hicolor/scalable/apps/$id.svg"
mkdir -p "$PREFIX/bin" "$tmp"/{bin,scripts,target/release} "$(dirname "$desktop")" "$(dirname "$icon")"
cp -r data "$tmp/"
cp scripts/install.sh "$tmp/scripts/"
cd "$tmp"
cat > target/release/mm <<'APP'
#!/bin/sh
printf '%s %s\n' "$#" "$1" >> "$HOME/opened"
APP
cat > bin/xdg-mime <<'MIME'
#!/bin/sh
printf '%s\n' "$@" > "$HOME/mime"
MIME
chmod +x bin/xdg-mime
echo foreign > "$PREFIX/bin/mm"
if bash scripts/install.sh --no-build --no-mime || bash scripts/install.sh --uninstall; then exit 1; fi
grep -Fx foreign "$PREFIX/bin/mm"
mv "$PREFIX/bin/mm" unrelated
cat > bin/cargo <<'BUILD'
#!/bin/sh
echo foreign > "${CONFLICT:-$PREFIX/bin/mm}"
BUILD
chmod +x bin/cargo
if bash scripts/install.sh --no-mime; then exit 1; fi
cmp unrelated "$PREFIX/bin/mm"
mv "$PREFIX/bin/mm" during-build
# A late conflict must also roll back an already published binary.
if CONFLICT="$icon" bash scripts/install.sh --no-mime; then exit 1; fi
[[ ! -e "$PREFIX/bin/mm" && ! -e "$desktop" ]]
cmp unrelated "$icon"
mv "$icon" unrelated-icon
echo keep > original
ln -s "$tmp/original" "$desktop"
ln -s "$tmp/missing" "$icon"
bash scripts/install.sh --no-build --no-mime
[[ ! -e mime && $(cat original) == keep && ! -L "$desktop" && ! -L "$icon" ]]
cmp "data/icons/$id.svg" "$icon"
desktop-file-validate "$desktop"
first="$tmp/a 100%.png"
second="$tmp/ışık.jpg"
touch "$first" "$second"
gio launch "$desktop" "$first" "$second"
for i in {1..50}; do
    if [[ -f opened && $(wc -l < opened) -ge 2 ]]; then break; fi
    sleep .1
done
diff <(printf '1 %s\n' "$first" "$second" | sort) <(sort opened)
bash scripts/install.sh --no-build
grep -Fx image/png mime
if grep -Fx image/apng mime; then exit 1; fi
cp "$PREFIX/bin/mm" ours
cp unrelated "$PREFIX/bin/mm"
if bash scripts/install.sh --uninstall; then exit 1; fi
cmp unrelated "$PREFIX/bin/mm"
cp ours "$PREFIX/bin/mm"
bash scripts/install.sh --uninstall
[[ ! -e "$desktop" && ! -e "$icon" && ! -e "$PREFIX/bin/mm" ]]
