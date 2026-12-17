#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
    printf 'Usage: %s <rust-target> <android-abi>\n' "$0" >&2
    exit 2
fi

target=$1
abi=$2
case "$target:$abi" in
    x86_64-linux-android:x86_64 | aarch64-linux-android:arm64-v8a) ;;
    *) printf 'Unsupported Android target/ABI pair: %s / %s\n' "$target" "$abi" >&2; exit 2 ;;
esac

android_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
workspace_root=$(cd -- "$android_dir/../.." && pwd)
if [[ -f "$workspace_root/android-lab-env.sh" ]]; then source "$workspace_root/android-lab-env.sh"; fi
export RUSTUP_TOOLCHAIN=${SKULLFEED_ANDROID_TOOLCHAIN:-1.97.0}
export CARGO_NET_GIT_FETCH_WITH_CLI=true

: "${ANDROID_HOME:?android-lab-env.sh must set ANDROID_HOME}"
ndk=${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/30.0.16248370}
if [[ -z ${ANDROID_NDK_HOST_TAG:-} ]]; then
    case $(uname -s) in
        Darwin) ANDROID_NDK_HOST_TAG=darwin-x86_64 ;;
        Linux) ANDROID_NDK_HOST_TAG=linux-x86_64 ;;
        *) printf 'Set ANDROID_NDK_HOST_TAG to the installed NDK host tag.\n' >&2; exit 2 ;;
    esac
fi
toolchain="$ndk/toolchains/llvm/prebuilt/$ANDROID_NDK_HOST_TAG"
linker="$toolchain/bin/${target}24-clang"
if [[ ! -x $linker ]]; then
    printf 'Android linker not found: %s\n' "$linker" >&2
    exit 1
fi

export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$android_dir/build/rust}
export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$toolchain/bin/x86_64-linux-android24-clang"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$toolchain/bin/aarch64-linux-android24-clang"
export CC_x86_64_linux_android="$CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER"
export CXX_x86_64_linux_android="${CC_x86_64_linux_android}++"
export AR_x86_64_linux_android="$toolchain/bin/llvm-ar"
export CC_aarch64_linux_android="$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"
export CXX_aarch64_linux_android="${CC_aarch64_linux_android}++"
export AR_aarch64_linux_android="$toolchain/bin/llvm-ar"
CARGO_TARGET_X86_64_LINUX_ANDROID_RUSTFLAGS="${CARGO_TARGET_X86_64_LINUX_ANDROID_RUSTFLAGS:-} -C link-arg=-lc++_shared"
CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="${CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS:-} -C link-arg=-lc++_shared"
export CARGO_TARGET_X86_64_LINUX_ANDROID_RUSTFLAGS CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS

cd "$workspace_root"
"${CARGO_BIN:-cargo}" build --locked --manifest-path "$android_dir/launcher/Cargo.toml" --target "$target"

native_dir=${SKULLFEED_ANDROID_NATIVE_DIR:-$android_dir/build/jni-$abi}
mkdir -p "$native_dir/$abi"
cp "$CARGO_TARGET_DIR/$target/debug/libskullfeed_android.so" "$native_dir/$abi/"
cp "$toolchain/sysroot/usr/lib/$target/libc++_shared.so" "$native_dir/$abi/"
"$toolchain/bin/llvm-strip" --strip-debug "$native_dir/$abi/libskullfeed_android.so"

"${GRADLE_BIN:-gradle}" --no-daemon -p "$android_dir" \
    -PskullfeedNativeDir="$native_dir" \
    -PandroidAbi="$abi" \
    -Pandroid.aapt2FromMavenOverride="$ANDROID_HOME/build-tools/36.0.0/aapt2" \
    :app:assembleDebug

apk="$android_dir/app/build/outputs/apk/debug/app-debug.apk"
build_dir="$android_dir/build"
verified_apk="$build_dir/app-debug-$abi.apk"
mkdir -p "$build_dir"
temporary_apk=$(mktemp "$build_dir/.app-debug-$abi.XXXXXX")
cleanup() {
    if [[ -n ${temporary_apk:-} ]]; then rm -f -- "$temporary_apk"; fi
}
trap cleanup EXIT

cp -- "$apk" "$temporary_apk"
"${PYTHON:-python3}" "$android_dir/../tools/verify_apk.py" \
    --apk "$temporary_apk" --abi "$abi"
mv -f -- "$temporary_apk" "$verified_apk"
temporary_apk=

printf 'APK: %s\n' "$apk"
printf 'Verified %s APK: %s\n' "$abi" "$verified_apk"
