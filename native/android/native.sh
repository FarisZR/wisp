#!/usr/bin/env bash
# Builds the Rust engine for Android and generates its Kotlin bindings.
# Usage: native.sh <debug|release> <jniLibs dir> <kotlin dir> [abi...]
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
profile=$1 libs=$2 kotlin=$3
shift 3
[ $# -gt 0 ] || set -- arm64-v8a armeabi-v7a x86_64

sdk=${ANDROID_HOME:-$HOME/Android/Sdk}
ndk=${ANDROID_NDK_HOME:-$(ls -d "$sdk"/ndk/* | sort -V | tail -1)}
host=$(uname -s | tr '[:upper:]' '[:lower:]')-x86_64
bin=$ndk/toolchains/llvm/prebuilt/$host/bin
api=30

cd "$here/.."
flag=() out=debug
[ "$profile" = release ] && flag=(--release) && out=release
targets=()
for abi in "$@"; do
  case $abi in
    arm64-v8a) target=aarch64-linux-android clang=aarch64-linux-android ;;
    armeabi-v7a) target=armv7-linux-androideabi clang=armv7a-linux-androideabi ;;
    x86_64) target=x86_64-linux-android clang=x86_64-linux-android ;;
    *) echo "unknown ABI $abi" >&2; exit 1 ;;
  esac
  upper=$(tr 'a-z-' 'A-Z_' <<<"$target")
  export "CARGO_TARGET_${upper}_LINKER=$bin/$clang$api-clang"
  # 16 KB pages, required on newer devices.
  export "CARGO_TARGET_${upper}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384"
  export "CC_${target//-/_}=$bin/$clang$api-clang" "AR_${target//-/_}=$bin/llvm-ar"
  targets+=(--target "$target")
done
# One invocation, so that cargo builds the targets side by side. The bindings
# are read from an unstripped host build of the same source.
hosttriple=$(rustc -vV | sed -n 's/^host: //p')
cargo build -p wisp-ffi --lib "${flag[@]}" --config 'profile.release.strip="debuginfo"' \
  "${targets[@]}" --target "$hosttriple"
for abi in "$@"; do
  case $abi in
    arm64-v8a) target=aarch64-linux-android ;;
    armeabi-v7a) target=armv7-linux-androideabi ;;
    x86_64) target=x86_64-linux-android ;;
  esac
  mkdir -p "$libs/$abi"
  "$bin/llvm-strip" --strip-unneeded -o "$libs/$abi/libwisp_ffi.so" "target/$target/$out/libwisp_ffi.so"
done
case $(uname -s) in Darwin) ext=dylib ;; *) ext=so ;; esac
cargo run -q -p wisp-ffi --features bindgen --bin uniffi-bindgen -- \
  generate --library "target/$hosttriple/$out/libwisp_ffi.$ext" --language kotlin --no-format --out-dir "$kotlin"
