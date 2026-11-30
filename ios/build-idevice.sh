#!/usr/bin/env bash
# Builds jkcoxson/idevice's C library for iPhone and drops idevice.h +
# libidevice_ffi.a into ios/vendor/. Needs a Mac with Xcode and Rust.
# Pinned to the commit the Swift code was written against; bump deliberately.
set -euo pipefail

IDEVICE_REPO="https://github.com/jkcoxson/idevice.git"
IDEVICE_REV="c8fff6d7fb2690eaeb591ce510754effa7b1e19b"

here="$(cd "$(dirname "$0")" && pwd)"
work="$here/.build/idevice"
out="$here/vendor"

if [ ! -d "$work/.git" ]; then
  git clone "$IDEVICE_REPO" "$work"
fi
git -C "$work" fetch --quiet origin "$IDEVICE_REV" || true
git -C "$work" checkout --quiet "$IDEVICE_REV"

rustup target add aarch64-apple-ios

cd "$work/ffi"
BINDGEN_EXTRA_CLANG_ARGS="--sysroot=$(xcrun --sdk iphoneos --show-sdk-path)" \
IPHONEOS_DEPLOYMENT_TARGET=17.4 \
  cargo build --release --target aarch64-apple-ios

mkdir -p "$out"
cp "$work/ffi/idevice.h" "$out/idevice.h"
cp "$work/target/aarch64-apple-ios/release/libidevice_ffi.a" "$out/libidevice_ffi.a"
echo "idevice ready in $out"
