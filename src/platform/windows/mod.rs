pub(crate) mod audio;
pub(crate) mod capture;
pub(crate) mod clipboard;
pub(crate) mod inhibit;

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use wgpu::PresentMode;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use winit::event::KeyEvent;
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, ModifiersState};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
use winit::window::{Icon, WindowAttributes};

use super::Shell;

pub const SHELL: Shell = Shell::Native;
pub const PRESENT_MODE: PresentMode = PresentMode::Mailbox;
pub const SHORTCUT: ModifiersState = ModifiersState::CONTROL;

pub fn settings_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("Softsink").join("config.toml"))
}

pub fn monotonic_now() -> Duration {
    static FREQUENCY: OnceLock<u64> = OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
        let mut ticks_per_second = 0;
        unsafe { QueryPerformanceFrequency(&mut ticks_per_second) }.expect("QPC frequency");
        ticks_per_second as u64
    });
    let mut ticks = 0;
    unsafe { QueryPerformanceCounter(&mut ticks) }.expect("QPC counter");
    let ticks = ticks as u64;
    let nanos = (u128::from(ticks % frequency) * 1_000_000_000 / u128::from(frequency)) as u32;
    Duration::new(ticks / frequency, nanos)
}

pub fn window_attributes(_: &ActiveEventLoop, attributes: WindowAttributes) -> WindowAttributes {
    let icon = Icon::from_resource(1, None).ok();
    attributes
        .with_window_icon(icon.clone())
        .with_taskbar_icon(icon)
}

pub fn unmodified_key(event: &KeyEvent) -> Key {
    event.key_without_modifiers()
}
