mod audio;
mod capture;
mod decode;
mod icon;
mod orientation;
mod platform;
mod render;
mod scale;
mod settings;
#[cfg(any(target_os = "android", test))]
mod uac;
mod ui;
#[cfg(any(target_os = "android", test))]
mod uvc;

use std::error::Error;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, TouchPhase, WindowEvent};
use winit::event_loop::{
    ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy, OwnedDisplayHandle,
};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use capture::{Event, Inbox};
use platform::{clipboard, inhibit};
use render::Renderer;
use scale::View;
use settings::{LoadError, Settings};
use ui::{CopyInput, Ui};

#[cfg(any(target_os = "android", test))]
#[derive(Default)]
struct ModifierKeys([ModifiersState; 2]);

#[cfg(any(target_os = "android", test))]
impl ModifierKeys {
    fn update(&mut self, key: PhysicalKey, state: ElementState) -> ModifiersState {
        let held = match key {
            PhysicalKey::Code(KeyCode::ControlLeft) => Some((0, ModifiersState::CONTROL)),
            PhysicalKey::Code(KeyCode::ControlRight) => Some((1, ModifiersState::CONTROL)),
            PhysicalKey::Code(KeyCode::ShiftLeft) => Some((0, ModifiersState::SHIFT)),
            PhysicalKey::Code(KeyCode::ShiftRight) => Some((1, ModifiersState::SHIFT)),
            PhysicalKey::Code(KeyCode::AltLeft) => Some((0, ModifiersState::ALT)),
            PhysicalKey::Code(KeyCode::AltRight) => Some((1, ModifiersState::ALT)),
            PhysicalKey::Code(KeyCode::SuperLeft) => Some((0, ModifiersState::SUPER)),
            PhysicalKey::Code(KeyCode::SuperRight) => Some((1, ModifiersState::SUPER)),
            _ => None,
        };
        if let Some((side, modifier)) = held {
            self.0[side].set(modifier, state.is_pressed());
        }
        self.0[0] | self.0[1]
    }
}

enum Startup<T> {
    Blocked(Box<Blocked>),
    Running(T),
}

impl<T> Startup<T> {
    fn load<E: From<io::Error>>(
        path: Option<&Path>,
        start: impl FnOnce(Settings) -> Result<T, E>,
    ) -> Result<Self, E> {
        Ok(match Settings::load(path) {
            Ok(settings) => Self::Running(start(settings)?),
            Err(error) => Self::Blocked(Box::new(Blocked::new(error)?)),
        })
    }

    /// Starts the session with default settings once the user continues
    /// past the settings error.
    fn resume<E>(&mut self, start: impl FnOnce(Settings, &Path) -> Result<T, E>) -> Result<(), E> {
        if let Self::Blocked(blocked) = self
            && let Some(error) = &blocked.ui.settings_error
        {
            *self = Self::Running(start(Settings::default(), &error.path)?);
        }
        Ok(())
    }

    fn session_mut(&mut self) -> Option<&mut T> {
        match self {
            Self::Running(session) => Some(session),
            Self::Blocked(_) => None,
        }
    }
}

impl Startup<Session> {
    /// The interface in the window and what it draws from. A blocked
    /// startup has no inbox, since no source sends it frames.
    fn view(&mut self) -> (&mut Ui, &audio::Audio, Option<&Mutex<Inbox>>) {
        match self {
            Self::Blocked(blocked) => (&mut blocked.ui, &blocked.audio, None),
            Self::Running(session) => (&mut session.ui, &session.audio, Some(&session.inbox)),
        }
    }
}

/// The window's contents while a settings error holds startup: an interface
/// with no session behind it, so nothing reaches a source or the config
/// file until the user answers.
struct Blocked {
    ui: Ui,
    /// Audio that plays nothing, since no source is ever selected.
    audio: audio::Audio,
}

impl Blocked {
    fn new(error: LoadError) -> io::Result<Self> {
        Ok(Self {
            ui: Ui::blocked(error),
            audio: audio::Audio::new(1.0, false, false)?,
        })
    }
}

struct Session {
    audio: audio::Audio,
    inbox: Arc<Mutex<Inbox>>,
    ui: Ui,
    clipboard: Option<clipboard::Clipboard>,
    /// The thread writing settings, until `save_settings` joins it.
    saver: Option<JoinHandle<()>>,
    inhibitor: JoinHandle<()>,
    copier: Option<JoinHandle<()>>,
    #[cfg(target_os = "android")]
    scanner: JoinHandle<()>,
    #[cfg(target_os = "android")]
    capture: JoinHandle<()>,
}

struct App {
    startup: Startup<Session>,
    proxy: EventLoopProxy<Event>,
    #[cfg(target_os = "android")]
    active: bool,
    #[cfg(target_os = "android")]
    modifier_keys: ModifierKeys,
    modifiers: ModifiersState,
    /// The window and what draws to it, from `resumed` until `suspended`.
    renderer: Option<Renderer>,
    redraw_at: Option<Instant>,
    error: Option<Box<dyn Error>>,
}

#[cfg(target_os = "android")]
impl App {
    fn capture_active(&mut self, foreground: bool) {
        let Some(session) = self.startup.session_mut() else {
            return;
        };
        let active = foreground && self.renderer.is_some();
        if active != self.active {
            self.active = active;
            session.ui.capture_active(active);
            if !active {
                session.audio.select(None, false);
                self.modifier_keys = Default::default();
                self.modifiers = ModifiersState::empty();
            }
        }
    }
}

impl ApplicationHandler<Event> for App {
    /// Creates the window and its renderer. Desktop platforms resume once at
    /// startup, while mobile ones resume again each time the app returns to
    /// the foreground.
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderer.is_some() {
            return;
        }
        let result = (|| {
            let mut attributes = Window::default_attributes()
                .with_title("Softsink")
                // A smaller window leaves the side panel too little room.
                .with_min_inner_size(LogicalSize::new(640, 360));
            if let Startup::Running(session) = &self.startup
                && let Some([width, height]) = session.ui.settings.window_size
            {
                attributes = attributes.with_inner_size(LogicalSize::new(width, height));
            }
            let attributes = platform::window_attributes(event_loop, attributes);
            let hidden = !attributes.visible;
            let window = Arc::new(event_loop.create_window(attributes)?);
            let renderer = self.open_renderer(window.clone())?;
            self.startup.view().0.resize(&window, window.inner_size());
            Ok((renderer, hidden))
        })();
        match result {
            Ok((mut renderer, hidden)) => {
                // A window that starts hidden appears once it has a frame,
                // rather than showing what the system paints first. That
                // frame leaves video to a pass that knows the source and its
                // orientation, and a surface that needs reconfiguring gets
                // another try before the window shows regardless.
                if hidden {
                    let empty = Mutex::new(Inbox::default());
                    let (ui, audio, _) = self.startup.view();
                    for _ in 0..3 {
                        self.redraw_at = renderer.draw(&empty, ui, audio);
                        if renderer.presented {
                            break;
                        }
                    }
                    renderer.window.set_visible(true);
                }
                self.renderer = Some(renderer);
                #[cfg(target_os = "android")]
                self.capture_active(platform::foreground());
            }
            Err(error) => {
                self.error = Some(error);
                event_loop.exit();
            }
        }
    }

    /// Drops the window and its renderer when the platform takes the surface
    /// away. The interface state stays for the next `resumed`.
    fn suspended(&mut self, _: &ActiveEventLoop) {
        #[cfg(target_os = "android")]
        self.capture_active(false);
        self.renderer = None;
        self.redraw_at = None;
        self.startup.view().0.forget_input();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        // A failed startup is on its way out and leaves the settings as they
        // were.
        if self.error.is_some() || event_loop.exiting() {
            return;
        }
        #[cfg(target_os = "android")]
        if let Event::Lifecycle(state) = event {
            if state == -1 {
                event_loop.exit();
            } else {
                self.capture_active(state == 1);
            }
            return;
        }
        if matches!(event, Event::Frame)
            && let Some(renderer) = &self.renderer
            && let Some(reason) = renderer.device_loss()
        {
            let error = if renderer.presented {
                eprintln!("Graphics device lost: {reason}");
                let window = renderer.window.clone();
                self.renderer = None;
                self.redraw_at = None;
                self.startup.view().0.forget_input();
                match self.open_renderer(window) {
                    Ok(mut renderer) => {
                        // The new egui state has not seen the window gain
                        // focus, and shows keyboard focus only once it has.
                        let focused = renderer.window.has_focus();
                        renderer.window_event(&WindowEvent::Focused(focused));
                        self.renderer = Some(renderer);
                        return;
                    }
                    Err(error) => format!("Cannot restore graphics device: {error}"),
                }
            } else {
                format!("Graphics device lost before the first frame: {reason}")
            };
            self.error = Some(error.into());
            event_loop.exit();
            return;
        }
        let Some(session) = self.startup.session_mut() else {
            return;
        };
        let renderer = &mut self.renderer;
        let ui = &mut session.ui;
        match event {
            #[cfg(target_os = "android")]
            Event::Lifecycle(_) => unreachable!(),
            Event::Frame => {
                if let Some(renderer) = renderer {
                    renderer.window.request_redraw();
                }
            }
            Event::ModeFailed(source, mode) => ui.forget_mode(&source, mode),
            #[cfg(not(target_os = "windows"))]
            Event::Encoded(png) => {
                if let Some(clipboard) = &mut session.clipboard
                    && let Err(error) = clipboard.publish(png)
                {
                    eprintln!("Cannot copy the frame: {error}");
                }
            }
            #[cfg(target_os = "windows")]
            Event::ClipboardCopied => {
                ui.copied();
                if let Some(renderer) = renderer {
                    renderer.window.request_redraw();
                }
            }
            Event::Status(status) => {
                #[cfg(target_os = "android")]
                let select_audio = self.active;
                #[cfg(not(target_os = "android"))]
                let select_audio = true;
                if select_audio {
                    session.audio.select(
                        status.device.as_ref(),
                        ui.settings.audio_mute_playback_on_connect,
                    );
                }
                if status.mode.is_none()
                    && let Some(renderer) = renderer
                {
                    renderer.clear_video();
                }
                ui.set_status(status);
                if let Some(renderer) = renderer {
                    renderer.window.request_redraw();
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if event_loop.exiting() {
            return;
        }
        if matches!(event, WindowEvent::CloseRequested) {
            event_loop.exit();
            return;
        }
        let Some(renderer) = &mut self.renderer else {
            return;
        };
        #[cfg(target_os = "linux")]
        if let Some(clipboard) = self
            .startup
            .session_mut()
            .and_then(|session| session.clipboard.as_mut())
        {
            clipboard.input(&event);
        }
        let (ui, audio, inbox) = self.startup.view();
        let blocked = ui.settings_error.is_some();
        let window = renderer.window.clone();
        let mut redraw = false;
        #[cfg(target_os = "android")]
        match &event {
            WindowEvent::KeyboardInput { event, .. } => {
                self.modifiers = self.modifier_keys.update(event.physical_key, event.state);
            }
            WindowEvent::Focused(false) => {
                self.modifier_keys = Default::default();
                self.modifiers = ModifiersState::empty();
            }
            _ => {}
        }
        match &event {
            WindowEvent::CursorMoved { position, .. } => ui.pointer_moved(&window, *position),
            WindowEvent::CursorLeft { .. } => ui.pointer_left(),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } if let Some(edge) = ui.edge
                && window.fullscreen().is_none()
                && !window.is_maximized() =>
            {
                let _ = window.drag_resize_window(edge);
                return;
            }
            // A press on empty header space moves the window or completes a
            // double-click, and egui sees neither it nor its release.
            #[cfg(target_os = "macos")]
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } if ui.press_title_bar(&window) => return,
            #[cfg(target_os = "macos")]
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } if ui.release_title_bar(&window) => return,
            WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } => ui.activity(),
            WindowEvent::Touch(_) => ui.touched(),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            #[cfg(target_os = "android")]
            WindowEvent::KeyboardInput { event, .. }
                if blocked
                    && event.state == ElementState::Pressed
                    && event.logical_key == Key::Named(NamedKey::BrowserBack) =>
            {
                event_loop.exit();
                return;
            }
            // Shortcuts belong to the program, and egui gets only the keys
            // that navigate the controls. A settings error takes every key
            // from the program and gives it to egui for the dialog.
            // On Windows, winit synthesizes presses for keys already held when
            // the window gains focus, such as the Esc that closed another
            // window, and those are not shortcuts.
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } if !blocked
                && event.state == ElementState::Pressed
                && !event.repeat
                && !(cfg!(windows) && *is_synthetic) =>
            {
                match event.physical_key {
                    PhysicalKey::Code(KeyCode::F11)
                        if platform::SHELL != platform::Shell::Mobile =>
                    {
                        // Shows the controls so the egui pass runs and hides
                        // the cursor when they slide away.
                        ui.activity();
                        ui::toggle_fullscreen(&window);
                    }
                    #[cfg(target_os = "android")]
                    // Back closes what is open before it leaves the app.
                    _ if event.logical_key == Key::Named(NamedKey::BrowserBack) => {
                        if !ui.escape(renderer.egui_ctx(), &window) {
                            event_loop.exit();
                        }
                    }
                    PhysicalKey::Code(KeyCode::Escape) => {
                        ui.escape(renderer.egui_ctx(), &window);
                    }
                    _ if self.modifiers == platform::SHORTCUT
                        && platform::unmodified_key(event).as_ref() == Key::Character("c") =>
                    {
                        ui.copy = Some(CopyInput::Shortcut);
                    }
                    _ if zoom_modifiers(self.modifiers, platform::SHORTCUT) => {
                        #[cfg(target_os = "android")]
                        let key = platform::unmodified_key(event);
                        #[cfg(not(target_os = "android"))]
                        let key = &event.logical_key;
                        match key.as_ref() {
                            Key::Character("=" | "+") => {
                                ui.activity();
                                renderer.zoom(ui, 1.0);
                            }
                            Key::Character("-") => {
                                ui.activity();
                                renderer.zoom(ui, -1.0);
                            }
                            Key::Character("0") => {
                                ui.activity();
                                ui.view = View::default();
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
                redraw = true;
            }
            _ => {}
        }
        let for_egui = match &event {
            WindowEvent::KeyboardInput { event, .. } => {
                blocked
                    || platform::SHELL != platform::Shell::Mobile
                        && (event.state == ElementState::Released
                            || navigates(&event.logical_key, event.repeat, self.modifiers))
            }
            _ => true,
        };
        if for_egui {
            redraw |= renderer.window_event(&event);
        }
        // A Wayland compositor can refuse a copy once the window loses focus, so
        // egui handles input that can press the copy button before then, even
        // if the surface is not ready to draw on.
        let act = cfg!(target_os = "linux") && for_egui && activates(&event);
        match event {
            WindowEvent::Resized(size) => {
                let _ = renderer.resize(size);
                ui.resize(&window, size);
                window.request_redraw();
            }
            WindowEvent::Occluded(false) | WindowEvent::ScaleFactorChanged { .. } => {
                window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                let empty = Mutex::default();
                self.redraw_at = renderer.draw(inbox.unwrap_or(&empty), ui, audio);
            }
            _ if act => {
                renderer.handle_input(ui, audio);
                window.request_redraw();
            }
            // While video is live, the next frame picks up the input.
            _ if redraw && !renderer.live() => window.request_redraw(),
            _ => {}
        }
        if ui.quit {
            event_loop.exit();
        }
        // Quit wins when both dialog answers land in one frame, so a quitting
        // app never starts a session that saves over the malformed file.
        let resume = std::mem::take(&mut ui.continue_with_defaults) && !ui.quit;
        // Copies the frame on screen after a press of the copy button or the
        // copy shortcut. The next frame's upload queues after the snapshot, so
        // it cannot change the copied image.
        if let Some(input) = ui.copy.take()
            && let Some(session) = self.startup.session_mut()
            && let Some(clipboard) = &mut session.clipboard
            && let Some(snapshot) = renderer.snapshot()
        {
            #[cfg(target_os = "linux")]
            clipboard.copy(snapshot, input);
            #[cfg(not(target_os = "linux"))]
            {
                let _ = input;
                clipboard.copy(snapshot);
            }
        }
        if resume {
            self.resume(event_loop);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(renderer) = &self.renderer
            && self.redraw_at.is_some_and(|at| at <= Instant::now())
        {
            self.redraw_at = None;
            renderer.window.request_redraw();
        }
        #[cfg(not(target_os = "windows"))]
        if let Some(session) = self.startup.session_mut()
            && let Some(clipboard) = &mut session.clipboard
        {
            if clipboard.dispatch() {
                session.ui.copied();
                if let Some(renderer) = &self.renderer {
                    renderer.window.request_redraw();
                }
            }
            // Winit needs a deadline to dispatch a Wayland clipboard-only wake.
            if cfg!(target_os = "linux") && self.redraw_at.is_none() {
                event_loop.set_control_flow(ControlFlow::wait_duration(
                    std::time::Duration::from_secs(3600),
                ));
                return;
            }
        }
        event_loop.set_control_flow(
            self.redraw_at
                .map_or(ControlFlow::Wait, ControlFlow::WaitUntil),
        );
    }

    /// Quitting from the macOS app menu, the Dock, or logout ends the
    /// process after this callback without returning from `run_app`.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.save_settings();
    }
}

impl App {
    fn open_renderer(&self, window: Arc<Window>) -> Result<Renderer, Box<dyn Error>> {
        let renderer = pollster::block_on(Renderer::new(window, self.proxy.clone()))?;
        ui::theme(renderer.egui_ctx());
        renderer.window.request_redraw();
        Ok(renderer)
    }

    fn save_settings(&mut self) {
        if let Some(session) = self.startup.session_mut() {
            session.save_settings();
        }
    }

    /// Starts the session with default settings once the user continues
    /// past the settings error.
    fn resume(&mut self, event_loop: &ActiveEventLoop) {
        if let Err(error) = self.startup.resume(|settings, path| {
            Session::start(
                settings,
                Some(path.to_owned()),
                event_loop.owned_display_handle(),
                self.proxy.clone(),
            )
        }) {
            self.error = Some(error);
            event_loop.exit();
            return;
        }
        if let Some(renderer) = &self.renderer {
            let window = &renderer.window;
            self.startup.view().0.resize(window, window.inner_size());
            window.request_redraw();
        }
        #[cfg(target_os = "android")]
        self.capture_active(platform::foreground());
    }
}

impl Session {
    fn start(
        settings: Settings,
        path: Option<PathBuf>,
        display: OwnedDisplayHandle,
        proxy: EventLoopProxy<Event>,
    ) -> Result<Self, Box<dyn Error>> {
        let audio = audio::Audio::new(
            settings.audio_software_volume,
            settings.audio_software_muted,
            settings.audio_software_controls_only,
        )?;
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let (commands, receiver) = mpsc::channel();
        let (scan, requests) = mpsc::sync_channel(1);
        let scan_commands = commands.clone();
        let scanner = std::thread::Builder::new()
            .name("scan".into())
            .spawn(move || capture::scan_on_request(requests, scan_commands))?;
        let (save, changes) = mpsc::channel();
        let saver = std::thread::Builder::new()
            .name("settings".into())
            .spawn(move || settings::save_changes(path, changes))?;
        let (inhibition, states) = mpsc::channel();
        let inhibitor = std::thread::Builder::new()
            .name("inhibit".into())
            .spawn(move || inhibit::run(states))?;
        let (clipboard, copier) = match clipboard::Clipboard::start(display, proxy.clone()) {
            Ok((clipboard, copier)) => (Some(clipboard), Some(copier)),
            Err(error) => {
                eprintln!("Clipboard unavailable: {error}");
                (None, None)
            }
        };
        let capture_inbox = Arc::clone(&inbox);
        let source = settings.preferred_capture_source.clone();
        let modes = settings.capture_mode_by_source.clone();
        let capture = std::thread::Builder::new()
            .name("capture".into())
            .spawn(move || capture::run(capture_inbox, proxy, receiver, source, modes))?;
        #[cfg(not(target_os = "android"))]
        drop((scanner, capture));
        Ok(Self {
            audio,
            inbox,
            ui: Ui::new(commands, scan, settings, save, inhibition),
            clipboard,
            saver: Some(saver),
            inhibitor,
            copier,
            #[cfg(target_os = "android")]
            scanner,
            #[cfg(target_os = "android")]
            capture,
        })
    }

    fn finish(self) {
        let Self {
            audio,
            ui,
            clipboard,
            inhibitor,
            copier,
            #[cfg(target_os = "android")]
            scanner,
            #[cfg(target_os = "android")]
            capture,
            ..
        } = self;
        drop((ui, audio, clipboard));
        #[cfg(target_os = "android")]
        {
            let _ = scanner.join();
            let _ = capture.join();
        }
        let _ = inhibitor.join();
        if let Some(copier) = copier {
            let _ = copier.join();
        }
    }

    /// Saves the window size and waits for the settings to reach the disk.
    /// Calls after the first do nothing.
    fn save_settings(&mut self) {
        self.ui.save_window_size();
        self.ui.close_settings();
        if let Some(saver) = self.saver.take() {
            let _ = saver.join();
        }
    }
}

/// Whether `modifiers` select the zoom shortcuts: the platform's `shortcut`
/// modifier, optionally with Shift for keys such as `+`, and no other.
fn zoom_modifiers(modifiers: ModifiersState, shortcut: ModifiersState) -> bool {
    modifiers == shortcut || modifiers == shortcut | ModifiersState::SHIFT
}

/// Whether pressing `key` navigates or activates the controls. A modifier other
/// than Shift makes it someone else's shortcut, such as Alt+Space, and holding
/// Enter or Space activates a control once.
fn navigates(key: &Key, repeat: bool, modifiers: ModifiersState) -> bool {
    (modifiers - ModifiersState::SHIFT).is_empty()
        && match key {
            Key::Named(
                NamedKey::Tab
                | NamedKey::ArrowUp
                | NamedKey::ArrowDown
                | NamedKey::ArrowLeft
                | NamedKey::ArrowRight,
            ) => true,
            Key::Named(NamedKey::Enter | NamedKey::Space) => !repeat,
            _ => false,
        }
}

/// Whether `event` can activate a control. Every key press counts, since Tab
/// and the arrows move the focus that a following Enter or Space acts on.
fn activates(event: &WindowEvent) -> bool {
    match event {
        WindowEvent::KeyboardInput { event, .. } => event.state.is_pressed(),
        WindowEvent::MouseInput { state, button, .. } => {
            *button == MouseButton::Left && !state.is_pressed()
        }
        WindowEvent::Touch(touch) => touch.phase == TouchPhase::Ended,
        _ => false,
    }
}

/// Runs the app on `event_loop`, which the platform's entry point builds.
pub fn run(event_loop: EventLoop<Event>) -> Result<(), Box<dyn Error>> {
    #[cfg(target_os = "macos")]
    platform::name_process();
    let path = platform::settings_path();
    let proxy = event_loop.create_proxy();
    let startup = Startup::load(path.as_deref(), |settings| {
        Session::start(
            settings,
            path.clone(),
            event_loop.owned_display_handle(),
            proxy.clone(),
        )
    })?;
    let mut app = App {
        startup,
        proxy,
        #[cfg(target_os = "android")]
        active: false,
        #[cfg(target_os = "android")]
        modifier_keys: Default::default(),
        modifiers: ModifiersState::empty(),
        renderer: None,
        redraw_at: None,
        error: None,
    };
    let result = event_loop.run_app(&mut app);
    // An event loop that fails can return without calling `exiting`.
    app.save_settings();
    drop(app.renderer);
    if let Startup::Running(session) = app.startup {
        session.finish();
    }
    let error = app.error;
    result?;
    error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;
    use std::fs;

    #[test]
    fn settings_startup_waits_for_continue_and_preserves_the_file_until_save() {
        let directory = std::env::temp_dir().join(format!(
            "softsink-config-test-{}-{}",
            std::process::id(),
            platform::monotonic_now().as_nanos(),
        ));
        fs::create_dir(&directory).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let path = directory.join("config.toml");
        let _cleanup = Cleanup(directory);

        let mut startup = Startup::load(Some(&path), Ok::<_, io::Error>).unwrap();
        assert_eq!(startup.session_mut(), Some(&mut Settings::default()));
        assert!(!path.exists());

        let malformed = b"stats_visible = true\nwindow_size = [640,\n";
        fs::write(&path, malformed).unwrap();
        let error = Settings::load(Some(&path)).unwrap_err();
        assert_eq!(error.path, path);
        assert_eq!(
            error.detail,
            "Line 2, column 20: unclosed array, expected `]`"
        );
        let blocked = || {
            Startup::<Settings>::load::<io::Error>(Some(&path), |_| {
                panic!("started a session with malformed TOML")
            })
            .unwrap()
        };
        let mut startup = blocked();
        let Startup::Blocked(blocked_startup) = &startup else {
            panic!("missing settings error");
        };
        assert_eq!(
            blocked_startup.ui.settings_error.as_ref().unwrap().path,
            path
        );
        assert!(startup.session_mut().is_none());
        // Quitting drops the blocked startup.
        drop(startup);
        assert_eq!(fs::read(&path).unwrap(), malformed);

        let mut startup = blocked();
        startup
            .resume(|settings, save_path| {
                assert_eq!(save_path, path);
                Ok::<_, Infallible>(settings)
            })
            .unwrap();
        let settings = startup.session_mut().unwrap();
        assert_eq!(*settings, Settings::default());
        assert_eq!(fs::read(&path).unwrap(), malformed);

        settings.window_size = Some([800, 600]);
        let (save, changes) = mpsc::channel();
        save.send(settings.clone()).unwrap();
        drop(save);
        settings::save_changes(Some(path.clone()), changes);
        assert_eq!(Settings::load(Some(&path)).unwrap(), *settings);
        assert_ne!(fs::read(&path).unwrap(), malformed);
    }

    #[test]
    fn mobile_modifiers_track_both_sides_of_a_hardware_keyboard() {
        let mut keys = ModifierKeys::default();
        let mut key = |code, state| keys.update(PhysicalKey::Code(code), state);
        use ElementState::{Pressed, Released};
        key(KeyCode::ControlLeft, Pressed);
        key(KeyCode::ControlRight, Pressed);
        key(KeyCode::ControlLeft, Released);
        assert_eq!(key(KeyCode::KeyC, Pressed), ModifiersState::CONTROL);
        assert_eq!(
            key(KeyCode::ShiftRight, Pressed),
            ModifiersState::CONTROL | ModifiersState::SHIFT
        );
        assert_eq!(key(KeyCode::ControlRight, Released), ModifiersState::SHIFT);
        assert_eq!(key(KeyCode::ShiftRight, Released), ModifiersState::empty());
    }

    #[test]
    fn navigation_keys_take_shift_only_and_activate_once() {
        let none = ModifiersState::empty();
        let shift = ModifiersState::SHIFT;
        for (name, repeats) in [
            (NamedKey::Tab, true),
            (NamedKey::ArrowRight, true),
            (NamedKey::Enter, false),
            (NamedKey::Space, false),
        ] {
            let key = Key::Named(name);
            assert!(navigates(&key, false, none));
            assert!(navigates(&key, false, shift));
            assert_eq!(navigates(&key, true, none), repeats, "{key:?}");
            for other in [
                ModifiersState::CONTROL,
                ModifiersState::ALT,
                ModifiersState::SUPER,
            ] {
                assert!(!navigates(&key, false, other), "{key:?} {other:?}");
            }
        }
        assert!(!navigates(&Key::Named(NamedKey::Escape), false, none));
        assert!(!navigates(&Key::Character("c".into()), false, none));
    }

    #[test]
    fn a_left_release_or_a_lifted_finger_activates() {
        let device_id = winit::event::DeviceId::dummy();
        for (button, state, expected) in [
            (MouseButton::Left, ElementState::Released, true),
            (MouseButton::Left, ElementState::Pressed, false),
            (MouseButton::Right, ElementState::Released, false),
        ] {
            let event = WindowEvent::MouseInput {
                device_id,
                state,
                button,
            };
            assert_eq!(activates(&event), expected, "{event:?}");
        }
        for (phase, expected) in [
            (TouchPhase::Started, false),
            (TouchPhase::Moved, false),
            (TouchPhase::Ended, true),
            (TouchPhase::Cancelled, false),
        ] {
            let event = WindowEvent::Touch(winit::event::Touch {
                device_id,
                phase,
                location: (0.0, 0.0).into(),
                force: None,
                id: 0,
            });
            assert_eq!(activates(&event), expected, "{event:?}");
        }
        assert!(!activates(&WindowEvent::Focused(false)));
    }

    #[test]
    fn zoom_shortcuts_take_the_platform_modifier_and_shift_only() {
        let control = ModifiersState::CONTROL;
        let command = ModifiersState::SUPER;
        let shift = ModifiersState::SHIFT;
        let alt = ModifiersState::ALT;
        for (shortcut, other) in [(control, command), (command, control)] {
            assert!(zoom_modifiers(shortcut, shortcut));
            assert!(zoom_modifiers(shortcut | shift, shortcut));
            assert!(!zoom_modifiers(shortcut | alt, shortcut));
            assert!(!zoom_modifiers(shortcut | other, shortcut));
            assert!(!zoom_modifiers(other, shortcut));
            assert!(!zoom_modifiers(shift, shortcut));
        }
    }
}
