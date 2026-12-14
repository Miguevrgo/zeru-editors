#!/bin/bash
# Cross-build all release archives from Linux with Rust, Zig and tree-sitter-cli.
set -eu
cd "$(dirname "$0")"
(cd tree-sitter && tree-sitter generate --abi 14 && tree-sitter test)
export CARGO_PROFILE_RELEASE_STRIP=symbols
for pair in linux-x64:x86_64 linux-arm64:aarch64 macos-arm64:aarch64 macos-x64:x86_64; do
  platform=${pair%:*}
  arch=${pair#*:}
  dir=dist/$platform
  mkdir -p "$dir"
  if [[ $platform = linux* ]]; then
    target=$arch-unknown-linux-musl
    linker=rust-lld
    parser=$arch-linux-gnu
  else
    target=$arch-apple-darwin
    parser=$arch-macos
    linker="$PWD/$dir/linker"
    printf '#!/bin/sh\nexec zig cc -target %s "$@"\n' "$parser" > "$linker"
    chmod +x "$linker"
  fi
  cargo --config "target.$target.linker='$linker'" build --manifest-path server/Cargo.toml --release --locked --target "$target" -j2
  cp "server/target/$target/release/zeru-lsp" "$dir"
  zig cc -target "$parser" -O2 -shared -fPIC -Itree-sitter/src tree-sitter/src/parser.c -o "$dir/zeru.so"

  tar -czf "dist/zeru-$platform.tar.gz" -C "$dir" zeru-lsp zeru.so
done
version=$(sed -n 's/^version = "\(.*\)"/v\1/p' server/Cargo.toml)
(echo "$version"; cd dist && sha256sum zeru-{linux,macos}-{arm64,x64}.tar.gz) > release.txt
