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

# CI's cache restores $work/target before this runs, so the folder can exist
# without a checkout: init in place instead of cloning
if [ ! -d "$work/.git" ]; then
  mkdir -p "$work"
  git -C "$work" init --quiet
  git -C "$work" remote add origin "$IDEVICE_REPO"
fi
git -C "$work" fetch --quiet --depth 1 origin "$IDEVICE_REV"
git -C "$work" checkout --quiet --force "$IDEVICE_REV"

rustup target add aarch64-apple-ios

cd "$work/ffi"
BINDGEN_EXTRA_CLANG_ARGS="--sysroot=$(xcrun --sdk iphoneos --show-sdk-path)" \
IPHONEOS_DEPLOYMENT_TARGET=17.4 \
  cargo build --release --target aarch64-apple-ios

mkdir -p "$out"
cp "$work/ffi/idevice.h" "$out/idevice.h"
cp "$work/target/aarch64-apple-ios/release/libidevice_ffi.a" "$out/libidevice_ffi.a"
echo "idevice ready in $out"
