#!/bin/sh
set -eu

manifest="$(dirname "$0")/release.txt"
version=$(head -n 1 "$manifest")
prefix=${1:-"$HOME/.local"}
case $(uname -s) in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    *) echo "Unsupported system. Build zeru-lsp from source." >&2; exit 1 ;;
esac
case $(uname -m) in
    x86_64|amd64) arch=x64 ;;
    arm64|aarch64) arch=arm64 ;;
    *) echo "Unsupported CPU. Build zeru-lsp from source." >&2; exit 1 ;;
esac
asset=zeru-$os-$arch.tar.gz
expected=$(awk -v file="$asset" '$2 == file { print $1 }' "$manifest")
test -n "$expected" || { echo "No checksum for $asset" >&2; exit 1; }

mkdir -p "$prefix/bin" "$prefix/parser"
tmp=$(mktemp -d "$prefix/.zeru.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
curl -fsSL --proto '=https' --proto-redir '=https' --connect-timeout 10 --max-time 60 --retry 2 \
    "https://github.com/Miguevrgo/zeru-editors/releases/download/$version/$asset" -o "$tmp/$asset"
if command -v sha256sum >/dev/null; then
    actual=$(sha256sum "$tmp/$asset")
else
    actual=$(shasum -a 256 "$tmp/$asset")
fi
test "${actual%% *}" = "$expected" || { echo "Checksum mismatch for $asset" >&2; exit 1; }
tar -xzf "$tmp/$asset" -C "$tmp" zeru-lsp zeru.so
chmod 755 "$tmp/zeru-lsp"
mv -f "$tmp/zeru.so" "$prefix/parser/zeru.so"
mv -f "$tmp/zeru-lsp" "$prefix/bin/zeru-lsp"
