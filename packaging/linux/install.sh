#!/bin/sh
set -eu
cd "$(dirname "$0")"
prefix=${PREFIX:-"$HOME/.local"}
case "$prefix" in
    /*) ;;
    *) echo 'PREFIX must be absolute' >&2; exit 1 ;;
esac
app=xyz.brendynmarroquin.breader
refresh_mime() {
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$prefix/share/applications" >/dev/null 2>&1 || true
    fi
}
if [ "${1:-}" = --uninstall ]; then
    rm -f "$prefix/bin/b-reader" "$prefix/share/applications/$app.desktop" "$prefix/share/icons/hicolor/scalable/apps/$app.svg"
    rm -rf "$prefix/lib/b-reader"
    refresh_mime
    exit
fi
if [ "$#" -ne 0 ]; then
    echo 'Usage: [PREFIX=/usr/local] ./install.sh [--uninstall]' >&2
    exit 1
fi
mkdir -p "$prefix/lib" "$prefix/bin" "$prefix/share/applications" "$prefix/share/icons/hicolor/scalable/apps"
# Replace the complete bundle, retaining the running process's mapped inodes.
# This also removes libraries/assets no longer shipped by the new version.
stage=$(mktemp -d "$prefix/lib/.b-reader.XXXXXX")
previous=$stage.previous
trap 'if [ -d "$previous" ] && [ ! -e "$prefix/lib/b-reader" ]; then mv "$previous" "$prefix/lib/b-reader"; fi; rm -rf "$stage" "$previous"' EXIT HUP INT TERM
cp -R bundle/. "$stage/"
if [ -e "$prefix/lib/b-reader" ]; then mv "$prefix/lib/b-reader" "$previous"; fi
mv "$stage" "$prefix/lib/b-reader"
ln -sfn "$prefix/lib/b-reader/b-reader" "$prefix/bin/b-reader"
desktop_exec=$(printf '%s' "$prefix/lib/b-reader/b-reader" | sed 's/[\\"`$]/\\&/g')
while IFS= read -r line; do
    case "$line" in
        Exec=*) printf 'Exec="%s" %%f\n' "$desktop_exec" ;;
        *) printf '%s\n' "$line" ;;
    esac
done < "$app.desktop" > "$prefix/share/applications/$app.desktop"
cp icon.svg "$prefix/share/icons/hicolor/scalable/apps/$app.svg"
refresh_mime
echo "Installed B-Reader in $prefix. Ensure $prefix/bin is in PATH."
