# Skullfeed Android NativeActivity

This directory builds a debug APK with a Rust `cdylib` launcher and Android's
`NativeActivity`. The launcher is a standalone Cargo workspace with a path
dependency on Skullfeed (the relative manifest path is `../../skullfeed`).

Build either supported ABI from the repository root:

```sh
bash android/build-x86_64-debug.sh
bash android/build-arm64-debug.sh
```

Each script optionally sources `android-lab-env.sh`, builds the locked Rust launcher for
its target, stages the native library and NDK `libc++_shared.so`, and runs
Gradle `:app:assembleDebug`. The APK is written to
`android/app/build/outputs/apk/debug/app-debug.apk`; building the other ABI
replaces that APK. After assemble, the script verifies a staged copy before
atomically publishing the per-ABI artifact:

* `android/build/app-debug-arm64-v8a.apk`
* `android/build/app-debug-x86_64.apk`

The check requires the selected ABI's `libskullfeed_android.so` and
`libc++_shared.so`, rejects native libraries for another ABI, and checks every
packaged native ELF `PT_LOAD` segment for at least 16 KiB alignment and the
ELF-required file-offset/virtual-address congruence. It also runs
`zipalign -c -P 16 4` and `apksigner verify` from Android Build Tools 36.0.0.
If a check fails, the standard Gradle APK remains available for diagnosis but
the per-ABI verified output is not replaced. Set `CARGO_TARGET_DIR` or
`SKULLFEED_ANDROID_NATIVE_DIR` to change the corresponding generated-file
location.

To check an existing APK directly, run from the app directory after sourcing
the Android lab environment:

```sh
source ../android-lab-env.sh
python3 tools/verify_apk.py --apk android/app/build/outputs/apk/debug/app-debug.apk --abi arm64-v8a
```

Use `--abi x86_64` for an x86_64 APK. The verifier requires SDK Build Tools
36.0.0 via `ANDROID_HOME` or `ANDROID_SDK_ROOT`.

The Skullfeed crate must expose this Android entry point (with the same winit
version used by the launcher):

```rust
pub fn run_android(
    app: winit::platform::android::activity::AndroidApp,
) -> Result<(), Box<dyn std::error::Error>>
```

`android_main` in `launcher/src/lib.rs` is the NativeActivity callback and
forwards its `AndroidApp` to `skullfeed::run_android`.

The build expects Android SDK platform/build-tools 36, NDK
30.0.16248370, JDK 21, and Gradle 8.13. The APK supports API 24 and newer.

## Emulator acceptance

Use Rust 1.97.0 with `x86_64-linux-android` on Linux x86_64. Set `ANDROID_HOME`, `ANDROID_AVD_HOME` and `JAVA_HOME`, and provide Gradle on PATH or via `GRADLE_BIN`. Create a dedicated `skullfeed` API 36 x86_64 AVD. From the repo root, after the x86_64 build:

```sh
cargo xtask emulator --apk android/app/build/outputs/apk/debug/app-debug.apk \
  --component org.acoliver.skullfeed/android.app.NativeActivity --output /tmp/skullfeed-new-run
```

The harness reserves an unused port pair (default 5554/5555, override the even port with `SKULLFEED_EMULATOR_PORT`), starts a read-only AVD and targets only its serial. It saves the first and latest startup frames. Passing OCR does not establish accessibility. On the current RD pin Android exposes only the activity title to UI Automator; see [RD #474](https://github.com/acoliver/real-disunity/issues/474). The gate must fail until actual controls are accessible.

For an independent visual and SQLite diagnostic, run `python3 tools/verify_android_visual.py --apk android/app/build/outputs/apk/debug/app-debug.apk --output /tmp/skullfeed-visual-new`. This verifies Open, Back, left swipe, targeted Undo, portrait to landscape and back, same-process Home/resume and force-stop/relaunch with SQLite comparisons. It does not verify accessibility.

## Importing Markdown

Open a Markdown or text document with Skullfeed, or share text from another app. Confirm the import to stage a private copy (maximum 4 MiB). Document URIs require a temporary read grant; the app requests no broad storage permission. The Rust worker processes completed `.md` files on startup and return to the foreground. It removes committed staging copies and moves malformed input to `files/inbox/quarantine` without replacing the last valid revision.

Run `python3 tools/verify_android_import.py --apk android/app/build/outputs/apk/debug/app-debug.apk --output /tmp/skullfeed-import-new` from the repo root. The diagnostic cold-opens a Markdown document through Android MediaStore with a temporary read grant, then sends text Share intents to the running reader. It checks confirmation, changed titles, exact stored bytes, duplicate import and malformed input. Other providers are not covered.
