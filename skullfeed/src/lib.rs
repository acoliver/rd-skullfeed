pub use reader_core as data;
pub mod hosted_search;
pub mod inference;
pub mod research;
pub mod worker;

#[cfg(feature = "desktop")]
mod desktop;

#[cfg(target_os = "android")]
pub use desktop::run_android;
#[cfg(feature = "desktop")]
#[cfg(not(target_os = "android"))]
pub use desktop::{offscreen::verify_offscreen, run_desktop};
