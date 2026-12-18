//! Native iOS platform support for GPUI.
//!
//! This crate connects GPUI to UIKit, CoreText, and Metal through the shared
//! Apple renderer. It owns iOS application lifecycle, windowing, native
//! text input, safe-area and keyboard insets, and raw touch delivery.

#[cfg(any(target_os = "ios", test))]
mod accessibility;
#[cfg(any(target_os = "ios", test))]
mod accessory_keys;
#[cfg(any(target_os = "ios", test))]
mod backward_deletion;
#[cfg(target_os = "ios")]
pub mod ios;
#[cfg(any(target_os = "ios", test))]
mod key_repeat;
#[cfg(any(target_os = "ios", test))]
mod text_input_responder;
#[cfg(any(target_os = "ios", test))]
mod window_geometry;

#[cfg(target_os = "ios")]
pub use ios::{IosPlatform, current_platform};

/// The foreground color used by the iOS status bar.
#[cfg(target_os = "ios")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusBarContentStyle {
    /// Light status-bar content for dark backgrounds.
    Light,
    /// Dark status-bar content for light backgrounds.
    #[default]
    Dark,
}
