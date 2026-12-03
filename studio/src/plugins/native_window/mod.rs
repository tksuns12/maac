//! Cross-platform native floating plugin UI host window:
//! - macOS: Cocoa `NSWindow` + `NSView` (also supports AUv2 `AUCocoaUIBase` / `AUGenericView`)
//! - Windows: Win32 `HWND` (`user32.dll` / `kernel32.dll`)
//! - Linux: X11 `Window` (dynamically loaded `libX11.so.6` via `libloading`)
//!
//! All three backends compile offline with zero extra crate dependencies.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;
