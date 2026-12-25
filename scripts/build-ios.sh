#!/bin/sh
# Builds dist/brenreader-VERSION-unsigned.ipa for iPhone and iPad, to be signed
# by SideStore or the like. Needs Xcode and Rust.
#
# With "simulator" it only makes build/ios/Payload/brenReader.app for that.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
export IPHONEOS_DEPLOYMENT_TARGET=15.0
sdk=iphoneos platform=iPhoneOS kind=
if [ "${1:-}" = simulator ]; then
  sdk=iphonesimulator platform=iPhoneSimulator kind=-sim
fi

cargo rustc --locked --release --lib --crate-type staticlib --target "aarch64-apple-ios$kind"

app=build/ios/Payload/brenReader.app
rm -rf build/ios
mkdir -p "$app" dist
xcrun --sdk $sdk swiftc -swift-version 5 -Osize -wmo -module-name BrenReader \
  -target "arm64-apple-ios$IPHONEOS_DEPLOYMENT_TARGET${kind:+-simulator}" \
  -import-objc-header ios/brenreader.h ios/*.swift \
  -L "target/aarch64-apple-ios$kind/release" -lbrenreader -lsqlite3 -liconv \
  -Xlinker -dead_strip -Xlinker -no_exported_symbols -o "$app/brenReader"
xcrun strip -x "$app/brenReader"
xcrun ibtool --compile "$app/Launch.storyboardc" ios/Launch.storyboard
sed "s/VERSION/$version/; s/PLATFORM/$platform/" ios/Info.plist > "$app/Info.plist"
plutil -convert binary1 "$app/Info.plist"
cp ios/*.png "$app/"
scripts/licenses.py "aarch64-apple-ios$kind" > "$app/licenses.txt"
[ -z "$kind" ] || exit 0

ipa=$PWD/dist/brenreader-$version-unsigned.ipa
rm -f "$ipa"
cd build/ios
if command -v 7z > /dev/null; then
  # The same format, some 3 % smaller.
  7z a -tzip -mx=9 -mfb=258 -mpass=15 "$ipa" Payload > /dev/null
else
  zip -qr9X "$ipa" Payload
fi
ls -l "$ipa"
