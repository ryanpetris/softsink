pub(crate) mod audio;
pub(crate) mod capture;
pub(crate) mod clipboard;
pub(crate) mod inhibit;
mod usbfs;

use android_activity::AndroidApp;
use jni::objects::JIntArray;
use jni::strings::JNIStr;
use jni::{Env, JavaVM, objects::JObject, refs::Global};
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use winit::event::KeyEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, PhysicalKey};
use winit::platform::android::EventLoopBuilderExtAndroid;
use winit::window::{Fullscreen, Window, WindowAttributes};

use super::Shell;
use crate::capture::{Event, Source};

pub const SHELL: Shell = Shell::Mobile;
pub const PRESENT_MODE: wgpu::PresentMode = wgpu::PresentMode::Mailbox;
pub const SHORTCUT: ModifiersState = ModifiersState::CONTROL;

/// Whether Softsink draws the window's rounded corners itself. The system
/// frames this window.
pub const ROUNDS_CORNERS: bool = false;

pub fn round_corners(_: &Window, _: bool) {}

static ACTIVITY: Mutex<Option<(AndroidApp, EventLoopProxy<Event>)>> = Mutex::new(None);

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    let event_loop = EventLoop::with_user_event()
        .with_android_app(app.clone())
        .build()
        .expect("Android event loop");
    *ACTIVITY.lock().unwrap() = Some((app, event_loop.create_proxy()));
    if let Err(error) = crate::run(event_loop) {
        eprintln!("Softsink: {error}");
    }
    ACTIVITY.lock().unwrap().take();
}

/// Enters or leaves borderless fullscreen.
pub fn set_fullscreen(window: &Window, fullscreen: bool) {
    window.set_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_petris_softsink_SoftsinkActivity_lifecycle(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
    state: i32,
) {
    if let Some((_, proxy)) = &*ACTIVITY.lock().unwrap() {
        let _ = proxy.send_event(Event::Lifecycle(state));
    }
}

fn app() -> io::Result<AndroidApp> {
    ACTIVITY
        .lock()
        .unwrap()
        .as_ref()
        .map(|(app, _)| app.clone())
        .ok_or_else(|| io::Error::other("Activity closed"))
}

fn with_activity<T>(
    f: impl for<'a> FnOnce(&mut Env<'a>, &JObject<'_>) -> jni::errors::Result<T>,
) -> io::Result<T> {
    let app = app()?;
    // AndroidApp owns this global reference. Calling its methods directly also
    // resolves the Activity subclass on workers with a system class loader.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    vm.attach_current_thread(|env| {
        let raw = app.activity_as_ptr().cast();
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
        f(env, &activity)
    })
    .map_err(io::Error::other)
}

fn open_usb(source: &Source, method: &JNIStr) -> io::Result<(File, Vec<u8>, u8)> {
    let [fd, config] = with_activity(|env, activity| {
        let id = env.new_string(&source.id)?;
        let value = env
            .call_method(
                activity,
                method,
                jni::jni_sig!("(Ljava/lang/String;)[I"),
                &[(&id).into()],
            )?
            .l()?;
        let mut opened = [-1, 0];
        if !value.is_null() {
            env.cast_local::<JIntArray>(value)?
                .get_region(env, 0, &mut opened)?;
        }
        Ok(opened)
    })?;
    if fd < 0 {
        return Err(io::Error::other("USB permission or device unavailable"));
    }
    // Java detaches ownership of the duplicate to this caller.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.rewind()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((file, bytes, config as u8))
}

fn foreground_session() -> i32 {
    with_activity(|env, activity| {
        env.get_field(
            activity,
            jni::jni_str!("foregroundSession"),
            jni::jni_sig!("I"),
        )?
        .i()
    })
    .unwrap_or(0)
}

pub fn foreground() -> bool {
    foreground_session() != 0
}

pub fn settings_path() -> Option<PathBuf> {
    app()
        .ok()?
        .internal_data_path()
        .map(|dir| dir.join("config.toml"))
}

pub fn monotonic_now() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

pub fn window_attributes(_: &ActiveEventLoop, attributes: WindowAttributes) -> WindowAttributes {
    attributes
}

/// Lets the activity finish its first draw once a frame is presented, which
/// replaces the splash screen with the window.
pub fn show_window() {
    let _ = with_activity(|env, activity| {
        env.set_field(
            activity,
            jni::jni_str!("presented"),
            jni::jni_sig!("Z"),
            true.into(),
        )
    });
}

pub fn unmodified_key(event: &KeyEvent) -> Key {
    match event.logical_key.as_ref() {
        Key::Character("C" | "\u{3}") => Key::Character("c".into()),
        Key::Character(s) if !s.chars().any(char::is_control) => event.logical_key.clone(),
        _ => match event.physical_key {
            PhysicalKey::Code(KeyCode::KeyC) => Key::Character("c".into()),
            PhysicalKey::Code(KeyCode::Equal | KeyCode::NumpadAdd) => Key::Character("+".into()),
            PhysicalKey::Code(KeyCode::Minus | KeyCode::NumpadSubtract) => {
                Key::Character("-".into())
            }
            PhysicalKey::Code(KeyCode::Digit0 | KeyCode::Numpad0) => Key::Character("0".into()),
            _ => event.logical_key.clone(),
        },
    }
}
