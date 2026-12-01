#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::*;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub(crate) use self::windows::*;

/// How the window and its controls fit the platform. Each platform module
/// sets `SHELL` to one of these, so a build uses the others only in tests.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    /// An undecorated window with a header of its own that moves, resizes,
    /// and closes it, and a layout setting that chooses the header or the
    /// immersive bar.
    Custom,
    /// A window with the platform's borders and window buttons, which float
    /// over a header that takes the title bar's place. The controls sit in
    /// the header, or in the immersive bar while fullscreen.
    Native,
    /// A surface that fills the screen. The controls always float over the
    /// video, and touch is the main input.
    Mobile,
}

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub(crate) use android::*;
