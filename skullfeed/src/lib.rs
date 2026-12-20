pub use reader_core as data;
#[cfg(all(feature = "desktop", not(target_os = "android")))]
pub mod curl_transport;
pub mod hosted_search;
pub mod inference;
#[cfg(all(feature = "desktop", not(target_os = "android")))]
pub mod local_drafts;
pub mod research;
pub mod worker;

#[cfg(feature = "desktop")]
mod desktop;

#[cfg(target_os = "android")]
pub use desktop::run_android;
#[cfg(feature = "desktop")]
#[cfg(not(target_os = "android"))]
pub use desktop::run_desktop;
