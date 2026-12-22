#!/bin/sh
# Builds dist/b-reader-VERSION-linux-MACHINE.tar.xz. Needs Rust, a C compiler,
# make, libclang and Python.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
machine=$(uname -m)
name=b-reader-$version-linux-$machine
cargo build --locked --release

folder=build/linux/$name
rm -rf build/linux
mkdir -p "$folder" dist
cp target/release/b-reader LICENSE assets/icon.svg linux/install.sh linux/*.desktop "$folder/"
scripts/licenses.py "$machine-unknown-linux-gnu" > "$folder/licenses.txt"
tar -C build/linux --owner=0 --group=0 -c "$name" | xz -9e > "dist/$name.tar.xz"
ls -l "dist/$name.tar.xz"
