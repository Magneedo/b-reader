#!/bin/sh
# Installs brenReader from the folder this file is in, in place of any version
# that is there.
set -eu
cd "$(dirname "$0")"
prefix=${PREFIX:-"$HOME/.local"}
app=xyz.brendynmarroquin.breader
lib=$prefix/lib/brenreader
entry=$prefix/share/applications/$app.desktop
icon=$prefix/share/icons/hicolor/scalable/apps/$app.svg
case "$prefix:$*" in
    /*: | /*:--uninstall) ;;
    *) echo 'Usage: [PREFIX=/usr/local] ./install.sh [--uninstall]' >&2; exit 1 ;;
esac

if [ "$*" = --uninstall ]; then
    rm -rf "$lib" "$prefix/bin/brenreader" "$prefix/lib/b-reader" "$prefix/bin/b-reader" "$entry" "$icon"
else
    mkdir -p "$prefix/lib" "$prefix/bin" "${entry%/*}" "${icon%/*}"
    # Complete before it takes the place of the old one, which may be running.
    new=$(mktemp -d "$lib.XXXXXX")
    trap 'rm -rf "$new"' EXIT HUP INT TERM
    cp brenreader licenses.txt "$new/"
    chmod 755 "$new"
    rm -rf "$lib"
    mv "$new" "$lib"
    # Until version 0.5.0 it was called B-Reader.
    rm -rf "$prefix/lib/b-reader" "$prefix/bin/b-reader"
    ln -sfn "$lib/brenreader" "$prefix/bin/brenreader"
    cp icon.svg "$icon"
    # Menus may not look in PREFIX/bin.
    quoted=$(printf %s "$lib/brenreader" | sed 's/[\\"`$]/\\\\&/g; s/[&|]/\\&/g')
    sed "s|^Exec=brenreader|Exec=\"$quoted\"|" $app.desktop > "$entry"
    echo "brenReader is installed in $prefix. Its command is $prefix/bin/brenreader"
fi
if command -v update-desktop-database > /dev/null; then
    update-desktop-database "${entry%/*}" 2> /dev/null || true
fi
