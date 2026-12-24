#!/usr/bin/env bash
# Packs a finished build for a release.
# Usage: packaging/package.sh <program> <version> <system>
#   system: mac-arm64, mac-x64, linux-arm64, linux-x64 or windows-x64
# Writes dist/twigbird-<version>-<system>.tar.gz, or .zip for Windows.
set -euo pipefail
cd "$(dirname "$0")/.."
program=$1 version=$2 system=$3
name="twigbird-$version-$system"
folder="dist/$name"

rm -rf "$folder"
mkdir -p "$folder"
cp LICENSE "$folder/"

case $system in
  mac-*)
    app="$folder/Twigbird.app/Contents"
    mkdir -p "$app/MacOS" "$app/Resources"
    install -m 755 "$program" "$app/MacOS/Twigbird"
    cp assets/icon.icns "$app/Resources/"
    sed "s/VERSION/$version/" packaging/Info.plist > "$app/Info.plist"
    printf 'APPL????' > "$app/PkgInfo"
    codesign --force --sign - "$folder/Twigbird.app"
    ;;
  linux-*)
    install -m 755 "$program" "$folder/twigbird"
    cp packaging/twigbird.desktop "$folder/"
    cp assets/icon.png "$folder/twigbird.png"
    ;;
  windows-*)
    cp "$program" "$folder/twigbird.exe"
    (cd dist && 7z a "$name.zip" "$name" > /dev/null)
    exit
    ;;
  *)
    echo "Unknown system: $system" >&2
    exit 1
    ;;
esac
# Without this, tar on a Mac adds hidden "._" files.
export COPYFILE_DISABLE=1
tar -czf "$folder.tar.gz" -C dist "$name"
