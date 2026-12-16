#![cfg(target_os = "android")]

use winit::platform::android::activity::AndroidApp;

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    if let Err(error) = skullfeed::run_android(app) {
        eprintln!("Skullfeed startup failed: {error}");
    }
}
