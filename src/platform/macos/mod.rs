pub(crate) mod audio;
pub(crate) mod capture;
pub(crate) mod clipboard;
pub(crate) mod inhibit;

use std::env;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2::runtime::Bool;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaType};
use objc2_core_media::{CMClock, CMTime, CMTimeFlags};
use wgpu::PresentMode;
use winit::event::KeyEvent;
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, ModifiersState};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{Fullscreen, Window, WindowAttributes};

use super::Shell;

pub const SHELL: Shell = Shell::Native;

/// Metal has no mailbox mode. The window server composites every frame, so
/// presenting immediately does not tear.
pub const PRESENT_MODE: PresentMode = PresentMode::Immediate;

/// The modifier held for the copy and zoom shortcuts.
pub const SHORTCUT: ModifiersState = ModifiersState::SUPER;

/// Whether Softsink draws the window's rounded corners itself. The system
/// frames this window.
pub const ROUNDS_CORNERS: bool = false;

pub fn round_corners(_: &Window, _: bool) {}

pub fn settings_path() -> Option<PathBuf> {
    env::var_os("HOME").map(|home| {
        PathBuf::from(home).join("Library/Application Support/dev.petris.softsink/config.toml")
    })
}

/// Enters or leaves borderless fullscreen.
pub fn set_fullscreen(window: &Window, fullscreen: bool) {
    window.set_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
}

/// The host time clock, which AVFoundation stamps captured frames with.
pub fn monotonic_now() -> Duration {
    duration(unsafe { CMClock::host_time_clock().time() }).unwrap_or_default()
}

/// A valid, numeric, non-negative time as a duration.
fn duration(time: CMTime) -> Option<Duration> {
    if time.flags.0 & CMTimeFlags::Valid.0 == 0
        || time.flags.0 & CMTimeFlags::ImpliedValueFlagsMask.0 != 0
    {
        return None;
    }
    let value = u64::try_from(time.value).ok()?;
    let scale = u64::try_from(time.timescale)
        .ok()
        .filter(|&scale| scale != 0)?;
    let nanos = u128::from(value) * 1_000_000_000 / u128::from(scale);
    Some(Duration::from_nanos(nanos.try_into().unwrap_or(u64::MAX)))
}

pub fn window_attributes(_: &ActiveEventLoop, attributes: WindowAttributes) -> WindowAttributes {
    attributes
}

pub fn unmodified_key(event: &KeyEvent) -> Key {
    event.key_without_modifiers()
}

/// Asks for camera or microphone access the first time and waits for the
/// answer. `what` names the hardware in the error for a denied request.
fn authorize(media: Option<&AVMediaType>, what: &str) -> io::Result<()> {
    let media = media.ok_or_else(|| io::Error::other("AVFoundation lacks a media type"))?;
    let granted = autoreleasepool(|_| {
        match unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) } {
            AVAuthorizationStatus::Authorized => true,
            AVAuthorizationStatus::NotDetermined => {
                let (answer, granted) = mpsc::channel();
                let handler = RcBlock::new(move |allowed: Bool| {
                    let _ = answer.send(allowed.as_bool());
                });
                unsafe {
                    AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &handler)
                };
                granted.recv().unwrap_or(false)
            }
            _ => false,
        }
    });
    if granted {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{what} access is denied"),
        ))
    }
}
