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
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Window, WindowId};

use capture::{Event, Inbox};
use platform::{clipboard, inhibit};
use render::Renderer;
use scale::View;
use settings::Settings;
use ui::Ui;

/// The deadline an otherwise idle loop waits for. Winit runs no callback after
/// a wake that carries only clipboard events unless a deadline is set, and a
/// paste request from another program is such a wake.
const IDLE: Duration = Duration::from_secs(3600);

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

struct App {
    #[cfg(target_os = "android")]
    active: bool,
    #[cfg(target_os = "android")]
    modifier_keys: ModifierKeys,
    audio: audio::Audio,
    inbox: Arc<Mutex<Inbox>>,
    ui: Ui,
    clipboard: Option<clipboard::Clipboard>,
    modifiers: ModifiersState,
    /// The window and what draws to it, from `resumed` until `suspended`.
    renderer: Option<Renderer>,
    redraw_at: Option<Instant>,
    error: Option<Box<dyn Error>>,
    /// The thread writing settings, until `save_settings` joins it.
    saver: Option<JoinHandle<()>>,
}

#[cfg(target_os = "android")]
impl App {
    fn capture_active(&mut self, foreground: bool) {
        let active = foreground && self.renderer.is_some();
        if active != self.active {
            self.active = active;
            self.ui.capture_active(active);
            if !active {
                self.audio.select(None, false);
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
        let ui = &mut self.ui;
        let result = (|| {
            let mut attributes = Window::default_attributes()
                .with_title("Softsink")
                // A smaller window leaves the side panel too little room.
                .with_min_inner_size(LogicalSize::new(640, 360));
            if let Some([width, height]) = ui.settings.window_size.filter(|size| !size.contains(&0))
            {
                attributes = attributes.with_inner_size(LogicalSize::new(width, height));
            }
            let attributes = platform::window_attributes(event_loop, attributes);
            let hidden = !attributes.visible;
            let window = Arc::new(event_loop.create_window(attributes)?);
            let renderer = pollster::block_on(Renderer::new(window.clone()))?;
            ui::theme(renderer.egui_ctx());
            ui.resize(&window, window.inner_size());
            window.request_redraw();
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
                    for _ in 0..3 {
                        self.redraw_at = renderer.draw(&empty, &mut self.ui, &self.audio);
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
        self.ui.forget_input();
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: Event) {
        // A failed startup is on its way out and leaves the settings as they
        // were.
        if self.error.is_some() {
            return;
        }
        let renderer = &mut self.renderer;
        let ui = &mut self.ui;
        match event {
            #[cfg(target_os = "android")]
            Event::Lifecycle(-1) => _event_loop.exit(),
            #[cfg(target_os = "android")]
            Event::Lifecycle(state) => self.capture_active(state == 1),
            Event::Frame => {
                if let Some(renderer) = renderer {
                    renderer.window.request_redraw();
                }
            }
            Event::ModeFailed(source, mode) => ui.forget_mode(&source, mode),
            Event::Encoded(png) => {
                if let Some(clipboard) = &mut self.clipboard
                    && let Err(error) = clipboard.publish(png)
                {
                    eprintln!("Cannot copy the frame: {error}");
                }
            }
            Event::Status(status) => {
                #[cfg(target_os = "android")]
                let select_audio = self.active;
                #[cfg(not(target_os = "android"))]
                let select_audio = true;
                if select_audio {
                    self.audio
                        .select(status.device.as_ref(), ui.settings.mute_on_connect);
                }
                if status.mode.is_none()
                    && let Some(renderer) = renderer
                {
                    renderer.clear_video();
                }
                ui.set_status(status);
                if let Some(renderer) = renderer
                    && !renderer.live()
                {
                    renderer.window.request_redraw();
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(renderer) = &mut self.renderer else {
            return;
        };
        let ui = &mut self.ui;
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
            // Keys go to the program only, which keeps egui's keyboard
            // navigation off.
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat =>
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
                    _ if event.logical_key
                        == Key::Named(winit::keyboard::NamedKey::BrowserBack) =>
                    {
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
                        ui.copy = true;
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
        if !matches!(event, WindowEvent::KeyboardInput { .. }) {
            redraw |= renderer.window_event(&event);
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                renderer.resize(size);
                ui.resize(&window, size);
                window.request_redraw();
            }
            WindowEvent::Occluded(false) | WindowEvent::ScaleFactorChanged { .. } => {
                window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                self.redraw_at = renderer.draw(&self.inbox, ui, &self.audio);
                if ui.quit {
                    event_loop.exit();
                }
            }
            // While video is live, the next frame picks up the input.
            _ if redraw && !renderer.live() => window.request_redraw(),
            _ => {}
        }
        // Copies the frame on screen after a press of the copy button or the
        // copy shortcut. The next frame's upload queues after the snapshot, so
        // it cannot change the copied image.
        if std::mem::take(&mut ui.copy)
            && let Some(clipboard) = &self.clipboard
            && let Some(snapshot) = renderer.snapshot()
        {
            clipboard.copy(snapshot);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(renderer) = &self.renderer
            && self.redraw_at.is_some_and(|at| at <= Instant::now())
        {
            self.redraw_at = None;
            renderer.window.request_redraw();
        }
        let Some(clipboard) = &mut self.clipboard else {
            event_loop.set_control_flow(
                self.redraw_at
                    .map_or(ControlFlow::Wait, ControlFlow::WaitUntil),
            );
            return;
        };
        if clipboard.dispatch() {
            self.ui.copied();
            if let Some(renderer) = &self.renderer {
                renderer.window.request_redraw();
            }
        }
        let wake = self.redraw_at.unwrap_or_else(|| Instant::now() + IDLE);
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }

    /// Quitting from the macOS app menu, the Dock, or logout ends the
    /// process after this callback without returning from `run_app`.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.save_settings();
    }
}

impl App {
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

/// Runs the app on `event_loop`, which the platform's entry point builds.
pub fn run(event_loop: EventLoop<Event>) -> Result<(), Box<dyn Error>> {
    let path = platform::settings_path();
    let settings = Settings::load(path.as_deref());
    let audio = audio::Audio::new(
        settings.volume,
        settings.muted,
        settings.force_software_volume,
    )?;
    let inbox = Arc::new(Mutex::new(Inbox::default()));
    let proxy = event_loop.create_proxy();
    let (commands, receiver) = mpsc::channel();
    let (scan, requests) = mpsc::sync_channel(1);
    let scan_commands = commands.clone();
    let _scanner = std::thread::Builder::new()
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
    let (clipboard, copier) =
        match clipboard::Clipboard::start(event_loop.owned_display_handle(), proxy.clone()) {
            Ok((clipboard, copier)) => (Some(clipboard), Some(copier)),
            Err(error) => {
                eprintln!("Clipboard unavailable: {error}");
                (None, None)
            }
        };
    let capture_inbox = Arc::clone(&inbox);
    let source = settings.source.clone();
    let modes = settings.modes.clone();
    let _capture = std::thread::Builder::new()
        .name("capture".into())
        .spawn(move || capture::run(capture_inbox, proxy, receiver, source, modes))?;
    let mut app = App {
        #[cfg(target_os = "android")]
        active: false,
        #[cfg(target_os = "android")]
        modifier_keys: Default::default(),
        audio,
        inbox,
        ui: Ui::new(commands, scan, settings, save, inhibition),
        clipboard,
        modifiers: ModifiersState::empty(),
        renderer: None,
        redraw_at: None,
        error: None,
        saver: Some(saver),
    };
    let result = event_loop.run_app(&mut app);
    // An event loop that fails can return without calling `exiting`.
    app.save_settings();
    let error = app.error.take();
    drop(app);
    #[cfg(target_os = "android")]
    {
        let _ = _scanner.join();
        let _ = _capture.join();
    }
    let _ = inhibitor.join();
    if let Some(copier) = copier {
        let _ = copier.join();
    }
    result?;
    error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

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
