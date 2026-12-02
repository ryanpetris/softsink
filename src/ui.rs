use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender, SyncSender};
use std::time::{Duration, Instant};

use egui::containers::menu::{MenuButton, MenuConfig, SubMenuButton};
use egui::{
    Align, Align2, Atom, Button, Color32, CornerRadius, CursorIcon, Event, FontData,
    FontDefinitions, FontFamily, FontId, Frame, Id, LayerId, Margin, Order, PointerButton, Popup,
    PopupCloseBehavior, Rect, RichText, Sense, Shadow, Slider, Stroke, StrokeKind, TextStyle,
    UiBuilder, UiKind, UiStackInfo, pos2, vec2,
};
use egui_wgpu::ScreenDescriptor;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::window::{ResizeDirection, Window};

use crate::audio::{Audio, ControlKind, Readings};
use crate::capture::{Command, Mode, Source, Status};
use crate::icon;
use crate::orientation::{Orientation, Rotation};
use crate::platform::{self, Shell, monotonic_now};
use crate::render::{STALE, Sample, Stats, WINDOW};
use crate::scale::{Geometry, Scale, View};
use crate::settings::{Layout, LoadError, Settings};

const HIDE_AFTER: Duration = Duration::from_secs(2);
/// How long the copy button shows a check after a frame reaches the clipboard.
const COPIED_FOR: Duration = Duration::from_secs(1);
const SLIDE_SECONDS: f32 = 0.18;
/// Height of the framed layout's header bar, in points.
const HEADER_HEIGHT: f32 = 40.0;
/// Width of the band along the window border that resizes the window, in points.
const EDGE: f64 = 6.0;
/// How far in points the pointer may travel between a press and its release
/// for them to make a click.
#[cfg(target_os = "macos")]
const CLICK_DISTANCE: f32 = 4.0;
/// The side panel's narrowest width, in points. Sources with many pixel
/// formats widen it to fit their mode tables.
const PANEL_WIDTH: f32 = 300.0;
const PANEL_MARGIN: f32 = 12.0;
const PANEL_PADDING: f32 = 12.0;
/// Width of the settings error dialog in points.
const DIALOG_WIDTH: f32 = 400.0;
const DIALOG_PADDING: f32 = 20.0;
/// Height of the dialog's buttons, tall enough for a fingertip.
const ACTION_HEIGHT: f32 = 40.0;
const ACTION_PADDING: f32 = 16.0;
const ACTION_GAP: f32 = 8.0;
const MENU_WIDTH: f32 = 140.0;
const CELL_WIDTH: f32 = 60.0;
const CELL_SPACING: f32 = 4.0;
const VOLUME_WIDTH: f32 = 96.0;
/// Height of the panel's rows and buttons, tall enough for a fingertip.
const ROW_HEIGHT: f32 = 30.0;
/// Inset of a list's rows from its edge, in points.
const LIST_MARGIN: i8 = 3;
/// Inset of a tray's segments from its edge, in points.
const TRAY_MARGIN: i8 = 2;
const ICON_SIZE: f32 = 18.0;
/// How far a touch can move, in points, and still count as a tap. A
/// fingertip drifts further during a tap than egui's mouse default allows.
const TAP_SLOP: f32 = 16.0;
/// Font family of the icons. Icons stay out of the text families because the
/// text font has glyphs of its own at some of the icon code points.
const ICON_FONT: &str = "Phosphor";
const READOUT_SIZE: f32 = 12.0;
/// Indent of the parts of the latency under it in the readout.
const INDENT: f32 = 10.0;
const GRAPH_HEIGHT: f32 = 36.0;

const SURFACE: Color32 = Color32::from_rgba_premultiplied(16, 17, 20, 225);
const TEXT: Color32 = Color32::from_rgb(226, 228, 233);
const WEAK: Color32 = Color32::from_rgb(140, 145, 155);
/// Body text that reads below a title.
const MUTED: Color32 = Color32::from_rgb(181, 186, 196);
const ACCENT: Color32 = Color32::from_rgb(110, 168, 255);
/// Text on an accent fill.
const ON_ACCENT: Color32 = Color32::from_rgb(16, 17, 20);
/// What went wrong reading the settings.
const ERROR: Color32 = Color32::from_rgb(255, 143, 128);
/// The opaque fill of the dialog, a step above the floating surfaces.
const RAISED: Color32 = Color32::from_rgb(30, 32, 38);
const CLOSE: Color32 = Color32::from_rgb(196, 43, 28);
const BORDER: Stroke = Stroke {
    width: 1.0,
    color: Color32::from_rgba_premultiplied(18, 18, 18, 18),
};
/// The edge of the dialog, the panel, the bar, and the menus.
const HAIRLINE: Stroke = Stroke {
    width: 1.0,
    color: Color32::from_rgba_premultiplied(14, 14, 14, 14),
};
/// The fill of lists and trays, a step above the surface they sit on.
const INSET: Color32 = Color32::from_rgba_premultiplied(8, 8, 8, 8);
const SHADOW: Shadow = Shadow {
    offset: [0, 4],
    blur: 18,
    spread: 0,
    color: Color32::from_black_alpha(90),
};

/// A left press on empty header space, handled by the window instead of egui.
#[cfg(target_os = "macos")]
struct TitleBarPress {
    origin: egui::Pos2,
    /// Whether the press is the second click of a double-click.
    double: bool,
    /// Whether the pointer has left `CLICK_DISTANCE` of `origin`, so the
    /// press is no click.
    moved: bool,
    /// AppKit's press, until the window starts moving from it.
    native: Option<platform::Press>,
}

/// What asked for a copy of the frame on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyInput {
    Shortcut,
    /// A mouse click or a tap on the copy button.
    Pointer,
    /// Enter or Space on the copy button.
    Keyboard,
}

pub struct Ui {
    shell: Shell,
    status: Status,
    last_device: Option<Source>,
    last_mode: Option<Mode>,
    /// What the window says in place of working video.
    status_message: Option<&'static str>,
    window_size: Option<[u32; 2]>,
    pub settings: Settings,
    pub view: View,
    video_input: VideoInput,
    pub quit: bool,
    /// Requests a copy of the frame on screen. Set by the copy button and the
    /// copy shortcut.
    pub copy: Option<CopyInput>,
    copied_at: Option<Instant>,
    commands: Sender<Command>,
    scan: SyncSender<()>,
    save: Sender<Settings>,
    inhibition: Sender<bool>,
    source_menu_open: bool,
    panel: bool,
    last_activity: Instant,
    /// The border under the pointer. A press there resizes the window
    /// instead of reaching the interface. Only a window with a frame of its
    /// own has one.
    pub edge: Option<ResizeDirection>,
    /// The pointer in points, for telling where a press lands before egui
    /// sees it.
    #[cfg(target_os = "macos")]
    pointer: Option<egui::Pos2>,
    /// A left press on empty header space that egui never saw. Moving the
    /// pointer away moves the window, and releasing it in place completes the
    /// click.
    #[cfg(target_os = "macos")]
    title_bar_press: Option<TitleBarPress>,
    /// Whether the last left click was pressed and released on empty header
    /// space, so a second click there makes a double-click.
    #[cfg(target_os = "macos")]
    title_bar_click: bool,
    /// The right edge of the system's window buttons. A double-click on the
    /// header must not be released over the buttons.
    #[cfg(target_os = "macos")]
    window_buttons_end: f32,
    /// State from the latest pass, read by code that runs between passes.
    over_controls: bool,
    /// The header and the rects of its controls. The rest of the header is
    /// empty space, where a press moves the window.
    title_bar: Option<(Rect, [Rect; 2])>,
    menu_open: bool,
    /// Whether a control has keyboard focus.
    navigating: bool,
    shown: f32,
    /// Whether a drag on the volume slider has yet to change the level.
    volume_drag: bool,
    /// The settings error that holds startup. A dialog shows it until the
    /// user answers, and only the window's own controls take input until
    /// then.
    pub settings_error: Option<LoadError>,
    /// Set when the user continues past the settings error with default
    /// settings.
    pub continue_with_defaults: bool,
}

impl Ui {
    pub fn new(
        commands: Sender<Command>,
        scan: SyncSender<()>,
        settings: Settings,
        save: Sender<Settings>,
        inhibition: Sender<bool>,
    ) -> Self {
        let ui = Self {
            shell: platform::SHELL,
            status: Status::default(),
            last_device: None,
            last_mode: None,
            status_message: None,
            window_size: None,
            settings,
            view: View::default(),
            video_input: VideoInput::default(),
            quit: false,
            copy: None,
            copied_at: None,
            commands,
            scan,
            save,
            inhibition,
            source_menu_open: false,
            panel: false,
            last_activity: Instant::now(),
            edge: None,
            #[cfg(target_os = "macos")]
            pointer: None,
            #[cfg(target_os = "macos")]
            title_bar_press: None,
            #[cfg(target_os = "macos")]
            title_bar_click: false,
            #[cfg(target_os = "macos")]
            window_buttons_end: 0.0,
            over_controls: false,
            title_bar: None,
            menu_open: false,
            navigating: false,
            shown: 0.0,
            volume_drag: false,
            settings_error: None,
            continue_with_defaults: false,
        };
        ui.update_inhibition();
        ui
    }

    /// An interface for the window while `error` holds startup. It has the
    /// default settings and no session behind it, and its channels lead
    /// nowhere, so it reaches no source and saves nothing.
    pub fn blocked(error: LoadError) -> Self {
        Self {
            settings_error: Some(error),
            ..Self::new(
                mpsc::channel().0,
                mpsc::sync_channel(1).0,
                Settings::default(),
                mpsc::channel().0,
                mpsc::channel().0,
            )
        }
    }

    fn save_settings(&self) {
        let _ = self.save.send(self.settings.clone());
    }

    pub fn set_status(&mut self, status: Status) {
        let device_changed = status.device.is_some() && status.device != self.last_device;
        let mode_changed = status.mode.is_some() && status.mode != self.last_mode;
        if device_changed {
            self.last_device.clone_from(&status.device);
        }
        if mode_changed {
            self.last_mode = status.mode;
        }
        if device_changed || mode_changed {
            self.view = View::default();
        }
        self.status_message = status
            .diagnostic
            .map(|reason| reason.message())
            .or_else(|| status.device.is_none().then_some("No Signal"));
        self.status = status;
    }

    #[cfg(target_os = "android")]
    pub fn capture_active(&self, active: bool) {
        let _ = self.commands.send(Command::Active(active));
    }

    /// Inhibits screen blanking for as long as the option is on.
    fn update_inhibition(&self) {
        let _ = self.inhibition.send(self.settings.keep_screen_awake);
    }

    pub fn forget_mode(&mut self, source: &str, mode: Mode) {
        if self.settings.capture_mode_by_source.get(source) == Some(&mode) {
            self.settings.capture_mode_by_source.remove(source);
            self.save_settings();
        }
    }

    pub fn orientation(&self) -> Orientation {
        self.status
            .device
            .as_ref()
            .and_then(|source| self.settings.video_orientation_by_source.get(&source.name))
            .copied()
            .unwrap_or_default()
    }

    /// Ends the settings thread once it writes what is queued. Later saves
    /// go nowhere.
    pub fn close_settings(&mut self) {
        self.save = mpsc::channel().0;
    }

    pub fn save_window_size(&mut self) {
        if let Some(size) = self.window_size
            && self.settings.window_size != Some(size)
        {
            self.settings.window_size = Some(size);
            self.save_settings();
        }
    }

    pub fn resize(&mut self, window: &Window, size: PhysicalSize<u32>) {
        #[cfg(target_os = "macos")]
        platform::place_window_buttons(window, HEADER_HEIGHT, false);
        let size = size.to_logical::<u32>(window.scale_factor());
        let size = [size.width, size.height];
        if window.fullscreen().is_none() && !window.is_maximized() && !size.contains(&0) {
            self.window_size = Some(size);
        }
    }

    /// Whether the controls float over the video instead of sitting in a
    /// header above it.
    fn immersive(&self, fullscreen: bool) -> bool {
        match self.shell {
            Shell::Custom => self.settings.window_layout == Layout::Immersive || fullscreen,
            Shell::Native => fullscreen,
            Shell::Mobile => true,
        }
    }

    /// Whether the window's corners are rounded. Only a window with a
    /// frame of its own rounds them, and the immersive layout keeps them
    /// square so no video is clipped.
    pub fn rounded_corners(&self, window: &Window) -> bool {
        self.shell == Shell::Custom
            && !self.immersive(window.fullscreen().is_some())
            && !window.is_maximized()
    }

    /// Whether the immersive controls show. An open menu, the panel, keyboard
    /// focus, or a settings error keeps them up until it ends, which restarts
    /// the timeout.
    fn awake(&self) -> bool {
        self.last_activity.elapsed() < HIDE_AFTER
            || self.over_controls
            || self.menu_open
            || self.panel
            || self.navigating
            || self.settings_error.is_some()
    }

    /// Whether the next frame draws any interface.
    pub fn visible(&self, window: &Window) -> bool {
        !self.immersive(window.fullscreen().is_some())
            || self.status_message.is_some()
            || self.settings.stats_visible
            || self.shown > 0.0
            || self.awake()
    }

    /// Top of the video area in points.
    pub fn video_top(&self, window: &Window) -> f32 {
        if self.immersive(window.fullscreen().is_some()) {
            0.0
        } else {
            HEADER_HEIGHT
        }
    }

    pub fn video_geometry(
        &self,
        top: f32,
        screen: &ScreenDescriptor,
        mode: Mode,
    ) -> Option<Geometry> {
        Geometry::new(
            self.settings.video_scale_mode,
            video_area(top, screen),
            self.orientation().size([mode.width, mode.height]),
        )
    }

    pub fn activity(&mut self) {
        self.last_activity = Instant::now();
    }

    /// Forgets the pointer and any drag or pinch in progress. Suspending
    /// drops input that egui has not handled yet, so the release that ends
    /// them may never arrive.
    pub fn forget_input(&mut self) {
        self.video_input = VideoInput::default();
    }

    /// Records a touch. On the mobile shell, where touch is the main input,
    /// a tap on the video shows the controls.
    pub fn touched(&mut self) {
        if self.shell == Shell::Mobile {
            self.activity();
        }
    }

    /// Shows a frame reaching the clipboard on the copy button, revealing
    /// the immersive bar so the check is seen.
    pub fn copied(&mut self) {
        self.copied_at = Some(Instant::now());
        self.activity();
    }

    /// Records pointer motion and which window border, if any, is under the
    /// pointer.
    pub fn pointer_moved(&mut self, window: &Window, position: PhysicalPosition<f64>) {
        self.activity();
        #[cfg(target_os = "macos")]
        {
            let pointer = position.to_logical(window.scale_factor());
            let pointer = egui::pos2(pointer.x, pointer.y);
            self.pointer = Some(pointer);
            if let Some(press) = &mut self.title_bar_press
                && pointer.distance(press.origin) > CLICK_DISTANCE
            {
                press.moved = true;
                // The release still belongs to the press after the window
                // starts moving, so egui never sees it.
                if press
                    .native
                    .as_ref()
                    .is_some_and(|native| native.drag(window))
                {
                    press.native = None;
                }
            }
        }
        let size = window.inner_size();
        let edge = EDGE * window.scale_factor();
        let resizable =
            self.shell == Shell::Custom && window.fullscreen().is_none() && !window.is_maximized();
        let north = position.y < edge;
        let south = position.y >= f64::from(size.height) - edge;
        let west = position.x < edge;
        let east = position.x >= f64::from(size.width) - edge;
        self.edge = match (north, south, west, east) {
            _ if !resizable => None,
            (true, _, true, _) => Some(ResizeDirection::NorthWest),
            (true, _, _, true) => Some(ResizeDirection::NorthEast),
            (_, true, true, _) => Some(ResizeDirection::SouthWest),
            (_, true, _, true) => Some(ResizeDirection::SouthEast),
            (true, ..) => Some(ResizeDirection::North),
            (_, true, ..) => Some(ResizeDirection::South),
            (.., true, _) => Some(ResizeDirection::West),
            (.., true) => Some(ResizeDirection::East),
            _ => None,
        };
    }

    pub fn pointer_left(&mut self) {
        self.edge = None;
        #[cfg(target_os = "macos")]
        {
            self.pointer = None;
        }
    }

    /// Whether `pos` is on empty header space.
    fn on_title_bar(&self, pos: egui::Pos2) -> bool {
        self.title_bar.is_some_and(|(header, controls)| {
            header.contains(pos) && controls.iter().all(|rect| !rect.contains(pos))
        })
    }

    /// Takes the left press AppKit is delivering if it lands on empty header
    /// space with no menu open, and returns whether it did. egui never sees a
    /// press it takes, since the window, not the interface, handles it.
    #[cfg(target_os = "macos")]
    pub fn press_title_bar(&mut self, window: &Window) -> bool {
        self.title_bar_press = None;
        let first_click = std::mem::take(&mut self.title_bar_click);
        let Some(origin) = self
            .pointer
            .filter(|&pos| !self.menu_open && self.on_title_bar(pos))
        else {
            return false;
        };
        let Some(native) = platform::Press::current(window) else {
            return false;
        };
        self.activity();
        self.title_bar_press = Some(TitleBarPress {
            origin,
            double: first_click && native.clicks() == 2,
            moved: false,
            native: Some(native),
        });
        true
    }

    /// Ends a press taken by `press_title_bar` and returns whether there was
    /// one. A double-click acts as on a title bar the system draws when both
    /// of its clicks are pressed and released on empty header space.
    #[cfg(target_os = "macos")]
    pub fn release_title_bar(&mut self, window: &Window) -> bool {
        let Some(press) = self.title_bar_press.take() else {
            return false;
        };
        self.activity();
        let click = !press.moved
            && self.pointer.is_some_and(|pos| {
                let buttons = platform::BUTTONS_LEFT as f32..=self.window_buttons_end;
                self.on_title_bar(pos) && !buttons.contains(&pos.x)
            });
        if click && press.double {
            platform::double_click_title_bar(window);
        }
        self.title_bar_click = click && !press.double;
        true
    }

    /// Closes an open menu or the panel, or otherwise leaves fullscreen or
    /// ends keyboard navigation, and returns whether it did any of these.
    pub fn escape(&mut self, ctx: &egui::Context, window: &Window) -> bool {
        let fullscreen = window.fullscreen().is_some();
        self.escape_from(ctx, fullscreen, || platform::set_fullscreen(window, false))
    }

    fn escape_from(
        &mut self,
        ctx: &egui::Context,
        fullscreen: bool,
        leave_fullscreen: impl FnOnce(),
    ) -> bool {
        if Popup::is_any_open(ctx) {
            Popup::close_all(ctx);
        } else if fullscreen && !self.panel {
            leave_fullscreen();
        } else if self.panel || self.navigating {
            self.panel = false;
            ctx.memory_mut(|memory| {
                if let Some(id) = memory.focused() {
                    memory.surrender_focus(id);
                }
            });
        } else {
            return false;
        }
        self.activity();
        true
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        window: &Window,
        mode: Option<Mode>,
        stats: &Stats,
        audio: &Audio,
        screen: &ScreenDescriptor,
    ) {
        // A window that went fullscreen or maximized under a resting pointer
        // no longer resizes from the edge the pointer was on.
        if window.fullscreen().is_some() || window.is_maximized() {
            self.edge = None;
        }
        let ctx = ui.ctx().clone();
        if ctx.input(|input| input.key_pressed(egui::Key::Tab)) {
            self.activity();
        }
        let rect = ui.max_rect();
        let mut over_controls = false;
        let top = self.video_top(window);
        let geometry = mode.and_then(|mode| self.video_geometry(top, screen, mode));
        let [_, area_height] = video_area(top, screen);
        let top_px = screen.size_in_pixels[1] - area_height;
        let video_rect = Rect::from_min_max(
            rect.min + vec2(0.0, top_px as f32 / screen.pixels_per_point),
            rect.max,
        );
        let pinch = self.shell == Shell::Mobile;
        self.video_input
            .apply(ui, video_rect, geometry, &mut self.view, pinch);
        if top == 0.0 {
            self.title_bar = None;
            self.source_menu_open = false;
            let awake = self.awake();
            if awake
                && !self.over_controls
                && !self.menu_open
                && !self.panel
                && !self.navigating
                && self.settings_error.is_none()
            {
                ctx.request_repaint_after(HIDE_AFTER.saturating_sub(self.last_activity.elapsed()));
            }
            self.shown = ctx.animate_bool_with_time(Id::unique("bar"), awake, SLIDE_SECONDS);
            let panel = ctx.animate_bool_with_time(Id::unique("panel"), self.panel, SLIDE_SECONDS);
            if self.shown == 0.0 {
                ctx.set_cursor_icon(CursorIcon::None);
            }
            let pointer = ctx.input(|input| input.pointer.hover_pos());
            let bar = (self.shown > 0.0).then(|| self.bar(&ctx, window, mode.is_some()));
            if let Some(rect) = bar {
                over_controls |= pointer.is_some_and(|pointer| rect.contains(pointer));
            }
            if panel > 0.0 {
                let rect = self.panel(&ctx, panel, audio, geometry, bar);
                over_controls |= pointer.is_some_and(|pointer| rect.contains(pointer));
                // A click or tap outside the panel and the bar closes the
                // panel, as one outside a menu closes the menu.
                let outside = ctx.input(|input| {
                    let release = input.events.iter().rev().find_map(|event| match event {
                        egui::Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed: false,
                            ..
                        } => Some(*pos),
                        _ => None,
                    });
                    input.pointer.any_click()
                        && !self.video_input.multi_touch
                        && release.is_some_and(|pos| {
                            !rect.contains(pos) && !bar.is_some_and(|bar| bar.contains(pos))
                        })
                });
                if outside {
                    self.panel = false;
                    self.activity();
                }
            }
        } else {
            // The header has no panel, so one left open in immersive closes,
            // and it does not slide out when the controls float again.
            self.panel = false;
            ctx.animate_bool_with_time(Id::unique("panel"), false, 0.0);
            self.header(ui, window, audio, mode.is_some(), geometry);
        }
        if let Some(message) = self.status_message {
            let painter = ui.painter();
            let galley = painter.layout_no_wrap(message.into(), FontId::proportional(18.0), TEXT);
            let center = rect.center() + vec2(0.0, top / 2.0);
            let text = Rect::from_center_size(center, galley.size());
            // The last good frame can stay on screen behind the message.
            if mode.is_some() {
                painter.rect_filled(text.expand2(vec2(14.0, 10.0)), 12, SURFACE);
            }
            painter.galley(text.min, galley, TEXT);
        } else if self.settings.stats_visible
            && let Some(mode) = mode
            && let Some(toggled) =
                readout(&ctx, top, mode, stats, &audio.readings(), &self.settings)
        {
            let open = match toggled {
                Breakdown::Latency => &mut self.settings.stats_latency_expanded,
                Breakdown::Audio => &mut self.settings.stats_audio_expanded,
            };
            *open = !*open;
            self.save_settings();
        }
        self.settings_error(&ctx, top);
        let navigating = match &self.settings_error {
            Some(_) => false,
            None => focus_ring(&ctx),
        };
        if self.navigating && !navigating {
            self.activity();
            ctx.request_repaint();
        }
        self.navigating = navigating;
        if let Some(edge) = self.edge {
            ctx.set_cursor_icon(resize_cursor(edge));
        }
        self.over_controls = over_controls;
        self.menu_open = Popup::is_any_open(&ctx);
    }

    /// Shows the settings error in a dialog centred under the header, over a
    /// backdrop that keeps input from the interface, and records the answer.
    /// The header stays clear of the backdrop so the window can still move,
    /// resize, and close. Quit comes first and Continue with Defaults last,
    /// in the accent, and Tab visits them in that order.
    fn settings_error(&mut self, ctx: &egui::Context, top: f32) {
        const CONTINUE: &str = "Continue with Defaults";
        const QUIT: &str = "Quit";
        let Some(error) = &self.settings_error else {
            return;
        };
        let screen = ctx.content_rect();
        let backdrop = screen.with_min_y(screen.top() + top);
        // The dialog's border lies outside its padding.
        let inset = 2.0 * (DIALOG_PADDING + BORDER.width);
        let width = DIALOG_WIDTH.min(backdrop.width() - 2.0 * PANEL_MARGIN) - inset;
        let dialog = egui::Area::new(Id::unique("settings_error"))
            // The dialog covers the bar and the panel, which are foreground
            // areas.
            .order(Order::Tooltip)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, top / 2.0))
            .show(ctx, |ui| {
                // The backdrop takes the pointer but not keyboard focus, so
                // Tab moves only between the dialog's buttons.
                ui.new_child(
                    UiBuilder::new()
                        .max_rect(backdrop)
                        .sense(Sense::CLICK | Sense::DRAG),
                )
                .set_min_size(backdrop.size());
                ui.painter()
                    .rect_filled(backdrop, 0.0, Color32::from_black_alpha(140));
                // The dialog is opaque so the window behind it does not show
                // through its text.
                Frame::new()
                    .fill(RAISED)
                    .stroke(HAIRLINE)
                    .corner_radius(16)
                    .shadow(Shadow {
                        offset: [0, 12],
                        blur: 40,
                        spread: 0,
                        color: Color32::from_black_alpha(140),
                    })
                    .inner_margin(DIALOG_PADDING)
                    .show(ui, |ui| {
                        ui.set_width(width.max(0.0));
                        ui.set_max_height((backdrop.height() - inset).max(0.0));
                        // The buttons sit side by side at the right edge when
                        // both labels fit on one row, and stack at full width
                        // in the same order otherwise.
                        let font = TextStyle::Button.resolve(ui.style());
                        let row = [QUIT, CONTINUE]
                            .map(|label| {
                                ui.painter()
                                    .layout_no_wrap(label.into(), font.clone(), TEXT)
                                    .size()
                                    .x
                                    + 2.0 * ACTION_PADDING
                            })
                            .iter()
                            .sum::<f32>()
                            + ACTION_GAP;
                        let side_by_side = row <= ui.available_width();
                        let actions = if side_by_side {
                            ACTION_HEIGHT
                        } else {
                            2.0 * ACTION_HEIGHT + ACTION_GAP
                        };
                        let above_actions = 16.0;
                        // The text scrolls when the window is too short for
                        // the whole dialog.
                        let reserved =
                            inset + above_actions + 2.0 * ui.spacing().item_spacing.y + actions;
                        let height = (backdrop.height() - reserved).max(0.0);
                        let details = (height - 2.0 * PANEL_MARGIN).max(30.0).min(height);
                        egui::ScrollArea::vertical()
                            .max_height(details)
                            .min_scrolled_height(0.0)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("Could Not Read config.toml")
                                        .size(20.0)
                                        .color(TEXT),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(
                                        "Continuing uses default settings and leaves the \
                                         file as is until Softsink next saves settings, \
                                         which replaces it.",
                                    )
                                    .color(MUTED),
                                );
                                ui.add_space(12.0);
                                Frame::new()
                                    .fill(Color32::from_black_alpha(70))
                                    .corner_radius(10)
                                    .inner_margin(Margin::symmetric(12, 10))
                                    .show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        ui.label(
                                            RichText::new(error.path.to_string_lossy())
                                                .size(12.0)
                                                .color(MUTED),
                                        );
                                        ui.add_space(2.0);
                                        ui.label(RichText::new(&error.detail).color(ERROR));
                                    });
                            });
                        ui.add_space(above_actions);
                        ui.spacing_mut().item_spacing = vec2(ACTION_GAP, ACTION_GAP);
                        if side_by_side {
                            ui.horizontal(|ui| {
                                ui.add_space(ui.available_width() - row);
                                let quit = action(ui, QUIT, false, 0.0).clicked();
                                (action(ui, CONTINUE, true, 0.0).clicked(), quit)
                            })
                            .inner
                        } else {
                            let width = ui.available_width();
                            let quit = action(ui, QUIT, false, width).clicked();
                            (action(ui, CONTINUE, true, width).clicked(), quit)
                        }
                    })
                    .inner
            });
        let rect = dialog.response.rect;
        // egui anchors the dialog using its size from the previous pass.
        if rect.width() <= backdrop.width()
            && rect.height() <= backdrop.height()
            && rect.center().distance(backdrop.center()) > 1.0
        {
            ctx.request_discard("Recenter the resized settings error");
        }
        let (proceed, quit) = dialog.inner;
        self.continue_with_defaults |= proceed;
        self.quit |= quit;
    }

    fn header(
        &mut self,
        ui: &mut egui::Ui,
        window: &Window,
        audio: &Audio,
        video: bool,
        geometry: Option<Geometry>,
    ) {
        let frame = Frame::new()
            .fill(SURFACE)
            .inner_margin(Margin::symmetric(8, 0));
        egui::Panel::top("header")
            .exact_size(HEADER_HEIGHT)
            .resizable(false)
            .frame(frame)
            .show(ui, |ui| {
                // The header is the window's title bar. A window with a frame
                // of its own moves, maximizes, and closes from it here. The
                // native shell's window buttons float over its left end, and
                // a press on empty header space moves the window or completes
                // a double-click there before egui sees it.
                let custom = self.shell == Shell::Custom;
                // Sensing clicks as well makes egui wait for pointer movement
                // before the drag starts, so a press on a header button stays
                // a click. Empty space takes no keyboard focus.
                let sense = Sense::CLICK | Sense::DRAG;
                let drag = custom.then(|| ui.interact(ui.max_rect(), Id::unique("header"), sense));
                // The menus come first so Tab follows the header from left to
                // right. The buttons keep their width, so the last pass tells
                // how much of it the menus and the volume slider can fill.
                let buttons_width = match self.title_bar {
                    Some((_, [_, buttons])) => buttons.width(),
                    None => {
                        ui.ctx().request_discard("Measure the header buttons");
                        0.0
                    }
                };
                let full = ui.max_rect();
                let buttons_left = full.right() - buttons_width;
                // Justifying the menu row to the header height keeps its buttons centered.
                let layout = egui::Layout::left_to_right(Align::Center).with_cross_justify(true);
                let builder = UiBuilder::new()
                    .max_rect(full.with_max_x(buttons_left - ui.spacing().item_spacing.x))
                    .layout(layout);
                let menus = ui
                    .scope_builder(builder, |ui| {
                        // All of the header but the window's own buttons
                        // belongs to the app, which a settings error holds
                        // until the user answers it.
                        if self.settings_error.is_some() {
                            hold_for_settings_error(ui);
                        }
                        // The menus start clear of the system's window buttons.
                        #[cfg(target_os = "macos")]
                        {
                            let end = platform::place_window_buttons(window, HEADER_HEIGHT, true);
                            self.window_buttons_end = end;
                            ui.add_space(end + 8.0 - ui.cursor().left());
                        }
                        self.header_menus(ui, audio, geometry)
                    })
                    .inner;
                let builder = UiBuilder::new()
                    .max_rect(full.with_min_x(buttons_left))
                    .layout(egui::Layout::left_to_right(Align::Center));
                let buttons = ui
                    .scope_builder(builder, |ui| {
                        ui.scope(|ui| {
                            if self.settings_error.is_some() {
                                hold_for_settings_error(ui);
                            }
                            self.copy_button(ui, video);
                            ui.add_space(8.0);
                            if custom && icon_button(ui, icon::MONITOR_PLAY, false).clicked() {
                                self.settings.window_layout = Layout::Immersive;
                                self.save_settings();
                            }
                            if icon_button(ui, icon::CORNERS_OUT, false).clicked() {
                                toggle_fullscreen(window);
                            }
                        });
                        if custom {
                            ui.add_space(8.0);
                            // The window's own buttons work during a settings
                            // error, but only its dialog takes keyboard focus.
                            let sense = if self.settings_error.is_some() {
                                Sense::CLICK
                            } else {
                                Sense::click()
                            };
                            let minimize = glyph_button(icon::MINUS, false).sense(sense);
                            if ui.add(minimize).clicked() {
                                window.set_minimized(true);
                            }
                            let maximized = window.is_maximized();
                            let maximize = if maximized { icon::COPY } else { icon::SQUARE };
                            let maximize = glyph_button(maximize, false).sense(sense);
                            if ui.add(maximize).clicked() {
                                window.set_maximized(!maximized);
                            }
                            if close_button(ui, sense).clicked() {
                                self.quit = true;
                            }
                        }
                        ui.min_rect()
                    })
                    .inner;
                let controls = [menus, buttons];
                let header = ui.max_rect() + frame.inner_margin;
                // A hairline parts the header from the video and the menus
                // that open over it.
                ui.painter().hline(
                    header.x_range(),
                    header.bottom() - HAIRLINE.width / 2.0,
                    HAIRLINE,
                );
                self.title_bar = Some((header, controls));
                // Only a press on empty header space moves the window, not
                // one that starts on a control and drags off it.
                let origin = ui.input(|input| input.pointer.press_origin());
                if let Some(drag) = &drag
                    && drag.drag_started_by(PointerButton::Primary)
                    && origin.is_some_and(|pos| self.on_title_bar(pos))
                    && window.drag_window().is_ok()
                {
                    ui.ctx().stop_dragging();
                }
                // A secondary click opens the window menu, as on a title bar
                // the system draws.
                if let Some(drag) = &drag
                    && drag.secondary_clicked()
                    && let Some(pos) = drag.interact_pointer_pos()
                    && self.on_title_bar(pos)
                {
                    let scale = ui.ctx().pixels_per_point();
                    window.show_window_menu(PhysicalPosition::new(pos.x * scale, pos.y * scale));
                }
                // egui pairs two clicks only when they release within the
                // click distance of each other, so a second release that far
                // from every control keeps both releases off the controls,
                // including disabled ones that egui does not hit-test.
                let margin = ui
                    .ctx()
                    .options(|options| options.input_options.max_click_dist);
                if let Some(drag) = drag
                    && drag.double_clicked()
                    && drag.interact_pointer_pos().is_some_and(|pos| {
                        controls
                            .iter()
                            .all(|rect| !rect.expand(margin).contains(pos))
                    })
                {
                    window.set_maximized(!window.is_maximized());
                }
            });
    }

    fn header_menus(
        &mut self,
        ui: &mut egui::Ui,
        audio: &Audio,
        geometry: Option<Geometry>,
    ) -> Rect {
        // An inside click can be a scrollbar click. Choices close their own menu.
        let config = MenuConfig::new()
            .style(menu_style)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside);
        egui::MenuBar::new()
            .style(|_: &mut egui::Style| {})
            .config(config.clone())
            .ui(ui, |ui| {
                // A pointer resting on a button of a menu bar switches to its
                // menu, which would replace one opened from the keyboard.
                let config = match focused(ui.ctx()) {
                    Some(_) => config,
                    None => MenuConfig::find(ui),
                };
                let info = UiStackInfo::new(UiKind::Menu)
                    .with_tag_value(MenuConfig::MENU_CONFIG_TAG, config);
                ui.scope_builder(UiBuilder::new().ui_stack_info(info), |ui| {
                    let source_menu_open = icon_menu(ui, icon::ARROW_SQUARE_IN, |ui, _| {
                        ui.set_min_width(MENU_WIDTH);
                        self.sources(ui);
                    });
                    if source_menu_open && !self.source_menu_open {
                        let _ = self.scan.try_send(());
                    }
                    self.source_menu_open = source_menu_open;
                    ui.add_enabled_ui(self.status.device.is_some(), |ui| {
                        icon_menu(ui, icon::WAVE_SQUARE, |ui, scrollbar_width| {
                            self.mode_menu(ui, scrollbar_width);
                        });
                    });
                    icon_menu(ui, icon::RESIZE, |ui, _| {
                        ui.set_min_width(MENU_WIDTH);
                        self.scales(ui, geometry, None);
                        self.reset_zoom(ui, geometry);
                    });
                    ui.add_enabled_ui(self.status.device.is_some(), |ui| {
                        icon_menu(ui, icon::DEVICE_ROTATE, |ui, _| {
                            self.orientations(ui, MENU_WIDTH);
                        });
                    });
                    icon_menu(ui, icon::GEAR_SIX, |ui, _| {
                        ui.set_min_width(MENU_WIDTH);
                        self.options(ui, audio);
                    });
                    let readings = audio.readings();
                    if readings.available || readings.unavailable {
                        ui.add_space(8.0);
                        self.audio_controls(ui, audio, VOLUME_WIDTH, readings.unavailable);
                    }
                    // The cursor marks the end of the controls within the full-width menu bar.
                    ui.min_rect()
                        .with_max_x(ui.cursor().left() - ui.spacing().item_spacing.x)
                })
                .inner
            })
            .inner
    }

    /// Shows the button bar centred at the bottom of the window.
    fn bar(&mut self, ctx: &egui::Context, window: &Window, video: bool) -> egui::Rect {
        let y = -20.0 + (1.0 - self.shown) * 80.0;
        egui::Area::new(Id::unique("bar"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, y))
            .constrain(false)
            .show(ctx, |ui| {
                card_frame().inner_margin(6).show(ui, |ui| {
                    // A settings error covers the bar, so its controls only
                    // look disabled here.
                    if self.settings_error.is_some() {
                        hold_for_settings_error(ui);
                    }
                    ui.horizontal(|ui| {
                        if icon_button(ui, icon::SLIDERS_HORIZONTAL, self.panel).clicked() {
                            self.panel = !self.panel;
                            // Touch on a desktop shell is not otherwise
                            // activity, and closing restarts the timeout.
                            self.activity();
                            if self.panel {
                                let _ = self.scan.try_send(());
                            }
                        }
                        self.copy_button(ui, video);
                        // A rule sets the window's actions apart from the
                        // video's.
                        if self.shell != Shell::Mobile {
                            ui.separator();
                        }
                        match self.shell {
                            Shell::Custom => {
                                if icon_button(ui, icon::APP_WINDOW, false).clicked() {
                                    if self.settings.window_layout != Layout::Framed {
                                        self.settings.window_layout = Layout::Framed;
                                        self.save_settings();
                                    }
                                    platform::set_fullscreen(window, false);
                                }
                                let fullscreen = window.fullscreen().is_some();
                                let glyph = if fullscreen {
                                    icon::CORNERS_IN
                                } else {
                                    icon::CORNERS_OUT
                                };
                                if icon_button(ui, glyph, false).clicked() {
                                    toggle_fullscreen(window);
                                }
                            }
                            // The bar shows only while fullscreen, so leaving
                            // fullscreen also brings back the header.
                            Shell::Native => {
                                if icon_button(ui, icon::CORNERS_IN, false).clicked() {
                                    platform::set_fullscreen(window, false);
                                }
                            }
                            Shell::Mobile => {}
                        }
                        // A mobile app closes the way the platform closes apps.
                        if self.shell != Shell::Mobile && close_button(ui, Sense::click()).clicked()
                        {
                            self.quit = true;
                        }
                    });
                });
            })
            .response
            .rect
    }

    fn panel(
        &mut self,
        ctx: &egui::Context,
        shown: f32,
        audio: &Audio,
        geometry: Option<Geometry>,
        bar: Option<Rect>,
    ) -> egui::Rect {
        let screen = ctx.content_rect();
        // The widest mode table sets the width, whichever frame sizes are
        // open, so opening one never resizes the panel.
        let columns = sizes(&self.status.modes)
            .into_iter()
            .map(|size| formats(&self.status.modes, size).len())
            .max()
            .unwrap_or(0) as f32;
        let table = columns * CELL_WIDTH + (columns - 1.0).max(0.0) * CELL_SPACING;
        let inset = ctx.global_style().spacing.indent + 2.0 * f32::from(LIST_MARGIN);
        let width = PANEL_WIDTH.max(table + inset + 2.0 * PANEL_PADDING);
        let x = screen.right() - (width + PANEL_MARGIN) * shown;
        // The panel stops above the bar wherever the two would overlap.
        let bottom = bar
            .filter(|bar| bar.right() > x && bar.left() < screen.right())
            .map_or(screen.bottom(), |bar| bar.top().min(screen.bottom()));
        egui::Area::new(Id::unique("panel"))
            .order(Order::Foreground)
            .fixed_pos(pos2(x, screen.top() + PANEL_MARGIN))
            .constrain(false)
            .show(ctx, |ui| {
                card_frame().inner_margin(PANEL_PADDING).show(ui, |ui| {
                    ui.set_width(width - 2.0 * PANEL_PADDING);
                    ui.set_max_height((bottom - screen.top() - 2.0 * PANEL_MARGIN - 24.0).max(0.0));
                    // The panel shrinks as far as needed to stay clear of the bar.
                    egui::ScrollArea::vertical()
                        .min_scrolled_height(0.0)
                        .show(ui, |ui| {
                            heading(ui, "Source");
                            list(ui, |ui| self.sources(ui));
                            if !self.status.modes.is_empty() {
                                heading(ui, "Mode");
                                self.mode_list(ui);
                            }
                            heading(ui, "Scale");
                            let width = ui.available_width();
                            self.scales(ui, geometry, Some(width));
                            self.reset_zoom(ui, geometry);
                            heading(ui, "Orientation");
                            self.orientations(ui, width);
                            let readings = audio.readings();
                            if readings.available || readings.unavailable {
                                heading(ui, "Audio");
                                ui.horizontal(|ui| {
                                    let unavailable = readings.unavailable;
                                    self.audio_controls(ui, audio, f32::INFINITY, unavailable);
                                });
                            }
                            heading(ui, "Options");
                            list(ui, |ui| self.options(ui, audio));
                            scroll_to_focus(ui);
                        });
                });
            })
            .response
            .rect
    }

    /// Shows the copy button, disabled without `video` and showing a check
    /// for a moment after a copy.
    fn copy_button(&mut self, ui: &mut egui::Ui, video: bool) {
        let left = self
            .copied_at
            .and_then(|at| COPIED_FOR.checked_sub(at.elapsed()));
        if let Some(left) = left {
            ui.ctx().request_repaint_after(left);
        }
        let glyph = if left.is_some() {
            icon::CHECK
        } else {
            icon::IMAGES
        };
        let button = ui
            .add_enabled_ui(video, |ui| icon_button(ui, glyph, false))
            .inner;
        if button.clicked() {
            self.copy = Some(if button.clicked_by(PointerButton::Primary) {
                CopyInput::Pointer
            } else {
                CopyInput::Keyboard
            });
        }
    }

    fn sources(&mut self, ui: &mut egui::Ui) {
        if self.status.devices.is_empty() {
            empty_row(ui, "No Sources Found");
        }
        for source in &self.status.devices {
            let current = self.status.device.as_ref() == Some(source);
            if ui.add(choice(current, &source.name).truncate()).clicked() {
                close_menu(ui);
                if !current {
                    let _ = self.commands.send(Command::Device(source.clone()));
                }
                if self.settings.preferred_capture_source.as_deref() != Some(&source.name) {
                    self.settings.preferred_capture_source = Some(source.name.clone());
                    self.save_settings();
                }
            }
        }
    }

    fn options(&mut self, ui: &mut egui::Ui, audio: &Audio) {
        if switch(ui, self.settings.stats_visible, "Show Stats") {
            self.settings.stats_visible = !self.settings.stats_visible;
            self.save_settings();
        }
        if switch(ui, self.settings.keep_screen_awake, "Keep Screen Awake") {
            self.settings.keep_screen_awake = !self.settings.keep_screen_awake;
            self.save_settings();
            self.update_inhibition();
        }
        let mute = self.settings.audio_mute_playback_on_connect;
        if switch(ui, mute, "Mute Playback on Connect") {
            self.settings.audio_mute_playback_on_connect = !mute;
            self.save_settings();
        }
        let forced = self.settings.audio_software_controls_only;
        if switch(ui, forced, "Force Software Volume") {
            self.settings.audio_software_controls_only = !forced;
            self.save_settings();
            audio.force_software(!forced);
        }
    }

    /// Shows the mute button and volume slider. Where `audio` reports a
    /// recording level or mute of the paired input's own, they set that, so
    /// other programs recording the card hear the same; otherwise, and
    /// always while the software volume is forced, they set Softsink's
    /// playback.
    fn audio_controls(&mut self, ui: &mut egui::Ui, audio: &Audio, width: f32, unavailable: bool) {
        let readings = audio.readings();
        let mut volume = crate::audio::unit(
            readings
                .level
                .unwrap_or(self.settings.audio_software_volume),
        );
        let mut muted = readings.muted_on_connect
            || readings
                .input_muted
                .unwrap_or(self.settings.audio_software_muted);
        let glyph = if unavailable {
            icon::SPEAKER_X
        } else if muted {
            icon::SPEAKER_SLASH
        } else if volume == 0.0 {
            icon::SPEAKER_NONE
        } else if volume < 0.5 {
            icon::SPEAKER_LOW
        } else {
            icon::SPEAKER_HIGH
        };
        // A press on one source cannot operate the next source's controls.
        let id = ui.make_persistent_id(self.status.device.as_ref().map(|source| &source.id));
        ui.push_id(id, |ui| {
            if unavailable || (readings.muted_on_connect && readings.controls_pending) {
                ui.disable();
            }
            let clicked = icon_button(ui, glyph, false).clicked();
            if clicked {
                muted = !muted;
            }
            // The level fills the slider's track in the accent.
            ui.visuals_mut().selection.bg_fill = ACCENT;
            ui.spacing_mut().slider_width = width.min(ui.available_width());
            let slider = volume_slider(ui, &mut volume, readings.muted_on_connect);
            if slider.drag_started() {
                self.volume_drag = true;
            }
            if slider.changed() {
                // Moving the slider is a request to hear the result.
                muted = false;
                if readings.level.is_some() {
                    audio.set_level(volume);
                } else {
                    self.settings.audio_software_volume = volume;
                }
            }
            if clicked || slider.changed() {
                // A new slider gesture unmutes even an input muted elsewhere
                // since the last reading. A drag can start on the thumb
                // without changing the level until it moves.
                let gesture = slider.changed() && (self.volume_drag || !slider.dragged());
                match readings.input_muted {
                    Some(input_muted) if input_muted != muted || gesture => {
                        audio.set_input_muted(muted)
                    }
                    Some(_) => {}
                    None => self.settings.audio_software_muted = muted,
                }
                audio.set_gain(
                    self.settings.audio_software_volume,
                    self.settings.audio_software_muted,
                );
                audio.listen(
                    readings.level.map(|_| volume),
                    readings.input_muted.is_some(),
                );
            }
            if slider.changed() || slider.drag_stopped() {
                self.volume_drag = false;
            }
            // The arrow keys change the level without a drag.
            if clicked || slider.drag_stopped() || (slider.changed() && !slider.dragged()) {
                self.save_settings();
            }
        });
    }

    /// Shows the scales as a tray `tray` wide, or as rows of a menu without
    /// one. The current scale names the zoom while the view is zoomed.
    fn scales(&mut self, ui: &mut egui::Ui, geometry: Option<Geometry>, tray: Option<f32>) {
        let zoom = geometry.and_then(|geometry| geometry.zoom_label(self.view));
        let current = self.settings.video_scale_mode;
        let labels = Scale::ALL.map(|scale| match &zoom {
            Some(zoom) if scale == current => zoom.as_str(),
            _ => scale.name(),
        });
        let selected = Scale::ALL.iter().position(|&scale| scale == current);
        let picked = match tray {
            Some(width) => segments(ui, &labels, selected, width),
            None => {
                let mut picked = None;
                for (index, label) in labels.iter().enumerate() {
                    if ui.add(choice(selected == Some(index), label)).clicked() {
                        close_menu(ui);
                        picked = Some(index);
                    }
                }
                picked
            }
        };
        if let Some(scale) = picked.map(|index| Scale::ALL[index])
            && scale != current
        {
            self.settings.video_scale_mode = scale;
            self.view = View::default();
            self.save_settings();
        }
    }

    fn reset_zoom(&mut self, ui: &mut egui::Ui, geometry: Option<Geometry>) {
        if geometry
            .and_then(|geometry| geometry.zoom_label(self.view))
            .is_some()
            && ui.button("Reset Zoom").clicked()
        {
            close_menu(ui);
            self.view = View::default();
        }
    }

    /// Shows the rotations as a tray over the two flips, all at least
    /// `width` wide.
    fn orientations(&mut self, ui: &mut egui::Ui, width: f32) {
        let current = self.orientation();
        let mut orientation = current;
        ui.add_enabled_ui(self.status.device.is_some(), |ui| {
            let flips = [
                ("Flip Horizontal", &mut orientation.flip_horizontal),
                ("Flip Vertical", &mut orientation.flip_vertical),
            ];
            let gap = ui.spacing().item_spacing.x;
            let flip_width = flips
                .iter()
                .map(|(label, _)| button_width(ui, label))
                .fold(0.0, f32::max);
            let width = width.max(2.0 * flip_width + gap);
            let rotations = Rotation::ALL.map(Rotation::label);
            let selected = Rotation::ALL
                .iter()
                .position(|&rotation| rotation == orientation.rotation);
            if let Some(index) = segments(ui, &rotations, selected, width) {
                close_menu(ui);
                orientation.rotation = Rotation::ALL[index];
            }
            ui.horizontal(|ui| {
                ui.visuals_mut().widgets.inactive.weak_bg_fill = INSET;
                for (label, flipped) in flips {
                    let size = vec2((width - gap) / 2.0, ROW_HEIGHT);
                    if ui
                        .add(Button::new(label).selected(*flipped).min_size(size))
                        .clicked()
                    {
                        close_menu(ui);
                        *flipped = !*flipped;
                    }
                }
            });
        });
        if orientation != current
            && let Some(source) = &self.status.device
        {
            self.view = View::default();
            if orientation == Orientation::default() {
                self.settings
                    .video_orientation_by_source
                    .remove(&source.name);
            } else {
                self.settings
                    .video_orientation_by_source
                    .insert(source.name.clone(), orientation);
            }
            self.save_settings();
        }
    }

    fn mode_menu(&mut self, ui: &mut egui::Ui, scrollbar_width: f32) {
        ui.set_min_width(MENU_WIDTH);
        // Submenus anchor to the row's edge, inside the scroll area's gutter.
        let config = MenuConfig::find(ui);
        let gap = config.submenu_gap + scrollbar_width;
        let config = config.submenu_gap(gap);
        let current = self.status.mode;
        let spacing = ui.spacing();
        let row_height = spacing
            .interact_size
            .y
            .max(ui.text_style_height(&TextStyle::Button) + 2.0 * spacing.button_padding.y);
        let hover_margin = spacing.item_spacing / 2.0;
        let pointer = ui.ctx().pointer_hover_pos();
        for size in sizes(&self.status.modes) {
            let selected = current.is_some_and(|mode| [mode.width, mode.height] == size);
            let button = Button::selectable(selected, format!("{}x{}", size[0], size[1]))
                .right_text(SubMenuButton::arrow_atom(None));
            // egui tests submenu hover against the full row, even where the
            // scroll area clips it.
            let row = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), row_height));
            let clipped_hover = pointer.is_some_and(|pos| {
                row.expand2(hover_margin).contains(pos) && !ui.clip_rect().contains(pos)
            });
            if clipped_hover || !ui.is_rect_visible(row) {
                ui.add(button);
                continue;
            }
            let submenu = SubMenuButton::from_button(button).config(config.clone());
            submenu.ui(ui, |ui| {
                // Give a low submenu room for its headings and two rows.
                let top = row
                    .top()
                    .min(ui.ctx().content_rect().bottom() - 4.0 * ROW_HEIGHT);
                ui.push_id(egui::IdSalt::new((&self.status.device, size)), |ui| {
                    scroll_menu(ui, top, |ui, _| self.mode_grid(ui, size, current));
                });
            });
        }
    }

    /// Shows a row per frame size that opens on its mode table, the size of
    /// the current mode in the accent.
    fn mode_list(&mut self, ui: &mut egui::Ui) {
        let current = self.status.mode;
        list(ui, |ui| {
            ui.visuals_mut().collapsing_header_frame = true;
            for size in sizes(&self.status.modes) {
                let selected = current.is_some_and(|mode| [mode.width, mode.height] == size);
                let mut label = RichText::new(format!("{}x{}", size[0], size[1]));
                if selected {
                    label = label.color(ACCENT);
                }
                egui::CollapsingHeader::new(label)
                    .id_salt(size)
                    .default_open(selected)
                    .show(ui, |ui| {
                        ui.push_id(egui::IdSalt::new(&self.status.device), |ui| {
                            self.mode_grid(ui, size, current);
                        });
                    });
            }
        });
    }

    /// Shows the modes of one frame size as a table with a column per pixel
    /// format and a row per frame rate.
    fn mode_grid(&mut self, ui: &mut egui::Ui, size: [u32; 2], current: Option<Mode>) {
        let modes: Vec<Mode> = self
            .status
            .modes
            .iter()
            .copied()
            .filter(|mode| [mode.width, mode.height] == size)
            .collect();
        let formats = formats(&modes, size);
        let mut rates: Vec<_> = modes.iter().map(|mode| rate(*mode)).collect();
        rates.sort_by(|a, b| b.total_cmp(a));
        rates.dedup();
        // Every mode is a cell with a fill of its own, as tall as a tray's
        // segments, so the table reads as a grid with gaps where a format
        // lacks a rate.
        ui.visuals_mut().widgets.inactive.weak_bg_fill = INSET;
        ui.spacing_mut().interact_size.y = ROW_HEIGHT - 2.0 * f32::from(TRAY_MARGIN);
        egui::Grid::new(("modes", size))
            .spacing(vec2(CELL_SPACING, CELL_SPACING))
            .show(ui, |ui| {
                for format in &formats {
                    let label = egui::Label::new(RichText::new(format.name()).small().color(WEAK));
                    ui.add_sized([CELL_WIDTH, 16.0], label);
                }
                ui.end_row();
                for &fps in &rates {
                    for &format in &formats {
                        let mode = modes
                            .iter()
                            .find(|mode| mode.pixel == format && rate(**mode) == fps);
                        let Some(&mode) = mode else {
                            ui.label("");
                            continue;
                        };
                        let button = Button::new(fps.to_string())
                            .selected(current == Some(mode))
                            .min_size(vec2(CELL_WIDTH, 0.0));
                        if !ui.add(button).clicked() {
                            continue;
                        }
                        close_menu(ui);
                        if current != Some(mode)
                            && let Some(source) = &self.status.device
                        {
                            let _ = self.commands.send(Command::Mode(source.clone(), mode));
                            self.settings
                                .capture_mode_by_source
                                .insert(source.name.clone(), mode);
                            self.save_settings();
                        }
                    }
                    ui.end_row();
                }
            });
    }
}

pub fn video_area(top: f32, screen: &ScreenDescriptor) -> [u32; 2] {
    let [width, height] = screen.size_in_pixels;
    let top = (top * screen.pixels_per_point).round() as u32;
    [width, height.saturating_sub(top)]
}

#[derive(Default)]
struct VideoInput {
    pointer: Option<egui::Pos2>,
    dragging: bool,
    /// The fingers down, each with whether it landed on uncovered video.
    touches: Vec<(egui::TouchId, bool, egui::Pos2)>,
    /// The two-finger gesture in progress: whether it zooms the video, the
    /// view when it began, and the factor pinched since.
    gesture: Option<(bool, View, f64)>,
    /// Whether a second finger joined since the first one landed. egui
    /// reads the first finger's lift as a tap even when it ends a pinch.
    multi_touch: bool,
}

impl VideoInput {
    /// Pans and zooms the video from this pass's input. With `pinch`, two
    /// fingers never pan, and a pinch whose fingers land on the video zooms
    /// it.
    fn apply(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        geometry: Option<Geometry>,
        view: &mut View,
        pinch: bool,
    ) {
        use egui::{MouseWheelUnit, TouchPhase};

        let events = ui.input(|input| input.raw.events.clone());
        if events.is_empty() {
            return;
        }
        let ctx = ui.ctx();
        let video_layer = ui.layer_id();
        let uncovered =
            |pos| rect.contains(pos) && ctx.layer_id_at(pos).is_none_or(|top| top == video_layer);
        let pixels = ctx.pixels_per_point();
        let physical = |delta: egui::Vec2| [delta.x * pixels, delta.y * pixels];
        let points_per_step =
            f64::from(ctx.options(|options| options.input_options.line_scroll_speed));
        // Video zoom shares the ScrollArea's frame-level hover check.
        let wheel_pos = ctx
            .pointer_latest_pos()
            .filter(|_| ui.rect_contains_pointer(rect));

        for event in events {
            match event {
                Event::Touch { id, phase, pos, .. } if pinch => {
                    if phase == TouchPhase::Move {
                        let single = self.touches.len() == 1;
                        if let Some((_, video, last)) = self.touches.iter_mut().find(|t| t.0 == id)
                        {
                            if single
                                && *video
                                && let Some(geometry) = geometry.filter(|g| g.can_pan())
                            {
                                geometry.pan(view, physical(pos - *last));
                            }
                            *last = pos;
                        }
                        continue;
                    }
                    self.touches.retain(|t| t.0 != id);
                    if phase == TouchPhase::Start {
                        if self.touches.is_empty() {
                            self.multi_touch = false;
                        }
                        self.touches.push((id, uncovered(pos), pos));
                        self.multi_touch |= self.touches.len() >= 2;
                    }
                    self.dragging = false;
                    self.gesture = (self.touches.len() >= 2)
                        .then(|| (self.touches.iter().all(|t| t.1), *view, 1.0));
                }
                Event::PointerMoved(pos) | Event::PointerButton { pos, .. } => {
                    // The first finger of a pinch also moves the pointer,
                    // which would pan the video away from the pinch center.
                    if let Some(previous) = self.pointer.replace(pos)
                        && self.dragging
                        && self.touches.is_empty()
                        && let Some(geometry) = geometry
                    {
                        geometry.pan(view, physical(pos - previous));
                    }
                    if let Event::PointerButton {
                        button: PointerButton::Primary,
                        pressed,
                        ..
                    } = event
                    {
                        self.dragging = pressed
                            && self.touches.is_empty()
                            && geometry.is_some_and(Geometry::can_pan)
                            && uncovered(pos);
                    }
                }
                Event::PointerGone => {
                    self.pointer = None;
                    self.dragging = false;
                }
                Event::MouseWheel { unit, delta, .. } => {
                    let (Some(geometry), Some(pos)) = (geometry, wheel_pos) else {
                        continue;
                    };
                    let delta = f64::from(if delta.y.abs() >= delta.x.abs() {
                        delta.y
                    } else {
                        delta.x
                    });
                    let anchor = physical(pos - rect.min);
                    match unit {
                        MouseWheelUnit::Line => geometry.zoom(view, delta, anchor),
                        MouseWheelUnit::Point => {
                            geometry.scroll(view, delta, points_per_step, anchor)
                        }
                        MouseWheelUnit::Page => geometry.scroll(
                            view,
                            delta * f64::from(rect.height()),
                            points_per_step,
                            anchor,
                        ),
                    }
                }
                _ => {}
            }
        }
        let touch = ctx.input(egui::InputState::multi_touch);
        if let (Some(touch), Some((true, start, total)), Some(geometry)) =
            (touch, &mut self.gesture, geometry)
        {
            let factor = f64::from(touch.zoom_delta);
            *total *= factor;
            let anchor = physical(touch.center_pos - rect.min);
            geometry.pinch(view, factor, *start, *total, anchor);
        }
    }
}

/// Frame rate rounded to hundredths, which tells apart rates such as 60 and
/// 59.94 and prints without trailing zeros.
fn rate(mode: Mode) -> f64 {
    (mode.fps() * 100.0).round() / 100.0
}

/// Frame sizes, largest first. Sizes of equal area sort by their dimensions,
/// which puts repeats side by side for `dedup`.
fn sizes(modes: &[Mode]) -> Vec<[u32; 2]> {
    let mut sizes: Vec<_> = modes.iter().map(|mode| [mode.width, mode.height]).collect();
    sizes.sort_by_key(|&[width, height]| {
        std::cmp::Reverse((u64::from(width) * u64::from(height), width, height))
    });
    sizes.dedup();
    sizes
}

/// The pixel formats of one frame size in the order the device lists them,
/// one column each in its mode table. Devices can interleave formats, so
/// repeats are dropped wherever they appear.
fn formats(modes: &[Mode], size: [u32; 2]) -> Vec<crate::decode::PixelFormat> {
    let mut formats = Vec::new();
    for mode in modes
        .iter()
        .filter(|mode| [mode.width, mode.height] == size)
    {
        if !formats.contains(&mode.pixel) {
            formats.push(mode.pixel);
        }
    }
    formats
}

pub fn toggle_fullscreen(window: &Window) {
    platform::set_fullscreen(window, window.fullscreen().is_none());
}

fn resize_cursor(edge: ResizeDirection) -> CursorIcon {
    match edge {
        ResizeDirection::North => CursorIcon::ResizeNorth,
        ResizeDirection::South => CursorIcon::ResizeSouth,
        ResizeDirection::West => CursorIcon::ResizeWest,
        ResizeDirection::East => CursorIcon::ResizeEast,
        ResizeDirection::NorthWest => CursorIcon::ResizeNorthWest,
        ResizeDirection::NorthEast => CursorIcon::ResizeNorthEast,
        ResizeDirection::SouthWest => CursorIcon::ResizeSouthWest,
        ResizeDirection::SouthEast => CursorIcon::ResizeSouthEast,
    }
}

/// Disables the rest of `ui` while a settings error holds the app. Controls
/// that also disable themselves, such as those that need a source, keep the
/// same dimming rather than fading twice, so everything held looks alike.
fn hold_for_settings_error(ui: &mut egui::Ui) {
    ui.disable();
    ui.visuals_mut().disabled_alpha = 1.0;
}

fn icon_button(ui: &mut egui::Ui, glyph: &str, selected: bool) -> egui::Response {
    ui.add(glyph_button(glyph, selected))
}

/// Shows an icon button that opens a menu of `contents` and returns whether
/// the menu is open.
fn icon_menu(ui: &mut egui::Ui, glyph: &str, contents: impl FnOnce(&mut egui::Ui, f32)) -> bool {
    let id = ui.next_auto_id();
    let (button, menu) = MenuButton::from_button(glyph_button(glyph, false)).ui(ui, |ui| {
        let top = ui
            .ctx()
            .read_response(id)
            .map_or(0.0, |button| button.rect.bottom());
        scroll_menu(ui, top, contents);
    });
    // Keyboard focus inside a menu that closes returns to its button.
    let ctx = ui.ctx();
    let popup = Popup::default_response_id(&button);
    if !Popup::is_id_open(ctx, popup)
        && ctx.read_response(popup).is_some()
        && focused(ctx).is_some_and(|focus| focus.layer_id != button.layer_id)
    {
        button.request_focus();
    }
    menu.is_some()
}

/// The control with keyboard focus.
fn focused(ctx: &egui::Context) -> Option<egui::Response> {
    let id = ctx.memory(|memory| memory.focused())?;
    ctx.read_response(id)
}

/// Rings the control with keyboard focus while the window has it, and returns
/// whether there is one.
fn focus_ring(ctx: &egui::Context) -> bool {
    // A control that has just gone away still answers from the last pass.
    let shown = |id| ctx.viewport(|viewport| viewport.this_pass.widgets.contains(id));
    let Some(focus) = focused(ctx).filter(|focus| focus.has_focus() && shown(focus.id)) else {
        return false;
    };
    ctx.layer_painter(focus.layer_id)
        .with_clip_rect(focus.interact_rect)
        .rect_stroke(focus.rect, 8, Stroke::new(2.0, ACCENT), StrokeKind::Inside);
    true
}

/// Scrolls to a control of `ui` that just took keyboard focus.
fn scroll_to_focus(ui: &egui::Ui) {
    let focus = focused(ui.ctx()).filter(|focus| focus.layer_id == ui.layer_id());
    let id = focus.as_ref().map(|focus| focus.id);
    let last = ui.data_mut(|data| {
        let last = data.get_temp_mut_or_default::<Option<Id>>(ui.scope_id().with("focus"));
        std::mem::replace(last, id)
    });
    if let Some(focus) = focus.filter(|focus| last != Some(focus.id)) {
        ui.scroll_to_rect(focus.rect, None);
    }
}

fn close_menu(ui: &egui::Ui) {
    if egui::containers::menu::is_in_menu(ui) {
        ui.close_kind(egui::UiKind::Menu);
    }
}

/// Shows `contents` in a menu whose frame starts at `top` and scrolls where it
/// would pass the bottom of the window. The callback gets the reserved scrollbar width.
fn scroll_menu(ui: &mut egui::Ui, top: f32, contents: impl FnOnce(&mut egui::Ui, f32)) {
    let frame = Frame::popup(ui.style()).total_margin().sum().y;
    let bottom = ui.ctx().content_rect().bottom() - PANEL_MARGIN;
    // The popup inherits its previous size, which can be shorter than the window.
    ui.set_max_height((bottom - top - frame).max(ROW_HEIGHT));
    let width = ui.available_width();
    egui::ScrollArea::vertical()
        .min_scrolled_height(0.0)
        .show(ui, |ui| {
            let scrollbar_width = (width - ui.available_width()).max(0.0);
            contents(ui, scrollbar_width);
            scroll_to_focus(ui);
        });
}

fn glyph_button(glyph: &str, selected: bool) -> Button<'_> {
    let font = FontId::new(ICON_SIZE, FontFamily::Name(ICON_FONT.into()));
    Button::selectable(selected, RichText::new(glyph).font(font)).min_size(vec2(34.0, 30.0))
}

fn close_button(ui: &mut egui::Ui, sense: Sense) -> egui::Response {
    ui.scope(|ui| {
        let hovered = &mut ui.visuals_mut().widgets.hovered;
        hovered.weak_bg_fill = CLOSE;
        hovered.fg_stroke.color = Color32::WHITE;
        let active = &mut ui.visuals_mut().widgets.active;
        active.weak_bg_fill = CLOSE.gamma_multiply(0.8);
        active.fg_stroke.color = Color32::WHITE;
        ui.add(glyph_button(icon::X, false).sense(sense))
    })
    .inner
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).small().color(WEAK));
}

/// Titles a group of the panel's controls, apart from the group above it.
fn heading(ui: &mut egui::Ui, title: &str) {
    if ui.cursor().top() > ui.max_rect().top() {
        ui.add_space(8.0);
    }
    ui.label(RichText::new(title).size(12.0).color(MUTED));
}

/// Shows rows in one rounded inset, each row the full width and tall
/// enough for a fingertip.
fn list(ui: &mut egui::Ui, rows: impl FnOnce(&mut egui::Ui)) {
    Frame::new()
        .fill(INSET)
        .corner_radius(10)
        .inner_margin(LIST_MARGIN)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.spacing_mut().interact_size.y = ROW_HEIGHT;
            ui.with_layout(egui::Layout::top_down_justified(Align::Min), rows);
        });
}

/// A row that stands in for the rows of an empty list.
fn empty_row(ui: &mut egui::Ui, text: &str) {
    Frame::new()
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| ui.label(RichText::new(text).color(WEAK)));
}

/// A row of a single choice, tinted and checked while `selected`.
fn choice(selected: bool, label: &str) -> Button<'_> {
    let button = Button::selectable(selected, label);
    if selected {
        let font = FontId::new(ICON_SIZE - 4.0, FontFamily::Name(ICON_FONT.into()));
        button.right_text(RichText::new(icon::CHECK).font(font))
    } else {
        button
    }
}

/// Shows an option as a row with a switch at its end, and returns whether
/// the row was clicked.
fn switch(ui: &mut egui::Ui, on: bool, label: &str) -> bool {
    let knob = egui::IdSalt::new("switch");
    let row = Button::new(label)
        .right_text(Atom::custom(knob, vec2(28.0, 16.0)))
        .gap(8.0)
        .atom_ui(ui);
    row.response
        .widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, ui.is_enabled(), on, label));
    if let Some(rect) = row.rect(knob) {
        let shown = ui.ctx().animate_bool(row.response.id, on);
        let track = Color32::from_white_alpha(40).lerp_to_gamma(ACCENT, shown);
        let radius = rect.height() / 2.0;
        let x = egui::lerp(rect.left() + radius..=rect.right() - radius, shown);
        let painter = ui.painter();
        painter.rect_filled(rect, radius, track);
        painter.circle_filled(pos2(x, rect.center().y), radius - 2.5, TEXT);
    }
    row.response.clicked()
}

/// Shows mutually exclusive choices as the segments of one tray `width`
/// wide, and returns the index of the one clicked. The segments share out
/// whatever width their labels leave.
fn segments(
    ui: &mut egui::Ui,
    labels: &[&str],
    selected: Option<usize>,
    width: f32,
) -> Option<usize> {
    let mut picked = None;
    Frame::new()
        .fill(INSET)
        .corner_radius(10)
        .inner_margin(TRAY_MARGIN)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let widths: Vec<_> = labels.iter().map(|label| button_width(ui, label)).collect();
            let gaps = (labels.len() as f32 - 1.0) * ui.spacing().item_spacing.x;
            let spare = width - 2.0 * f32::from(TRAY_MARGIN) - gaps - widths.iter().sum::<f32>();
            let extra = (spare / labels.len() as f32).max(0.0);
            let height = ROW_HEIGHT - 2.0 * f32::from(TRAY_MARGIN);
            let inner_width = width - 2.0 * f32::from(TRAY_MARGIN);
            ui.set_min_width(inner_width);
            let layout = egui::Layout::left_to_right(Align::Center).with_main_wrap(spare < 0.0);
            ui.allocate_ui_with_layout(vec2(inner_width, height), layout, |ui| {
                for (index, (label, width)) in labels.iter().zip(widths).enumerate() {
                    let segment = Button::selectable(selected == Some(index), *label)
                        .min_size(vec2(width + extra, height));
                    if ui.add(segment).clicked() {
                        picked = Some(index);
                    }
                }
            });
        });
    picked
}

/// The width of a text button labelled `label`.
fn button_width(ui: &egui::Ui, label: &str) -> f32 {
    let font = TextStyle::Button.resolve(ui.style());
    let text = ui.painter().layout_no_wrap(label.into(), font, TEXT);
    text.size().x + 2.0 * ui.spacing().button_padding.x
}

/// Shows a filled dialog button at least `width` wide, in the accent when it
/// is the `primary` action, and ringed while it has keyboard focus.
fn action(ui: &mut egui::Ui, label: &str, primary: bool, width: f32) -> egui::Response {
    let (fill, text) = if primary {
        (ACCENT, ON_ACCENT)
    } else {
        (Color32::from_white_alpha(20), TEXT)
    };
    ui.scope(|ui| {
        ui.spacing_mut().button_padding.x = ACTION_PADDING;
        let widgets = &mut ui.visuals_mut().widgets;
        for (state, fill) in [
            (&mut widgets.inactive, fill),
            (
                &mut widgets.hovered,
                fill.lerp_to_gamma(Color32::WHITE, 0.12),
            ),
            (
                &mut widgets.active,
                fill.lerp_to_gamma(Color32::BLACK, 0.12),
            ),
        ] {
            state.weak_bg_fill = fill;
            state.fg_stroke.color = text;
        }
        let response = ui.add(Button::new(label).min_size(vec2(width, ACTION_HEIGHT)));
        if response.has_focus() {
            ui.painter().rect_stroke(
                response.rect.expand(2.0),
                10,
                Stroke::new(2.0, ACCENT),
                StrokeKind::Outside,
            );
        }
        response
    })
    .inner
}

/// The opaque raised card of the panel and the bar, like the dialog's.
fn card_frame() -> Frame {
    Frame::new()
        .fill(RAISED)
        .stroke(HAIRLINE)
        .corner_radius(14)
        .shadow(SHADOW)
}

/// Gives the menus the fill and edge of the panel's card.
fn menu_style(style: &mut egui::Style) {
    style.visuals.window_fill = RAISED;
    style.visuals.window_stroke = HAIRLINE;
    // Keep the scrollbar track outside the submenu rows' hover targets.
    style.spacing.scroll.floating = false;
}

fn overlay_frame() -> Frame {
    Frame::new()
        .fill(SURFACE)
        .stroke(BORDER)
        .corner_radius(12)
        .shadow(SHADOW)
}

/// A readout row whose label and arrow show or hide the rows under it.
enum Breakdown {
    Latency,
    Audio,
}

/// Shows the stats readout and returns the row the user toggled, if any.
/// Expanded audio rows show the current controls from `audio` and use
/// `stats` for the buffer depth and underruns.
fn readout(
    ctx: &egui::Context,
    top: f32,
    mode: Mode,
    stats: &Stats,
    audio: &Readings,
    settings: &Settings,
) -> Option<Breakdown> {
    let forced = settings.audio_software_controls_only;
    // Figures from a source that stopped sending frames show as placeholders.
    let fresh = stats
        .last_present
        .is_some_and(|at| monotonic_now().saturating_sub(at) < STALE);
    let fps = stats.fps.filter(|_| fresh);
    let summary = stats.summary.as_ref().filter(|_| fresh);
    let audio_figures = stats.audio.filter(|sample| {
        fresh
            && audio
                .figures
                .is_some_and(|live| live.stream_id == sample.stream_id)
    });
    let mut toggle = Rect::NOTHING;
    let mut audio_toggle = None;
    let readout = egui::Area::new(Id::unique("readout"))
        .order(Order::Foreground)
        .fixed_pos(pos2(12.0, top + 12.0))
        .interactable(false)
        .show(ctx, |ui| {
            overlay_frame().inner_margin(10).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(10.0, 2.0);
                // Rows take the height of their text rather than of a button,
                // which keeps the readout inside the smallest window.
                ui.spacing_mut().interact_size.y = 0.0;
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                ui.style_mut().override_font_id = Some(FontId::proportional(READOUT_SIZE));
                let number = text_width(ui, "999.9");
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "{} {}x{} @ {} fps",
                        mode.pixel.name(),
                        mode.width,
                        mode.height,
                        rate(mode)
                    ));
                    ui.add_space(16.0);
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let fps = figure(fps.map(|fps| fps as f32));
                    cell(ui, &fps, number, Align2::RIGHT_TOP, TEXT);
                    ui.label("fps presented");
                });
                ui.add_space(4.0);
                let rows = [
                    ("Latency", 0.0, summary.map(|summary| &summary.latency)),
                    ("Transfer", INDENT, summary.map(|summary| &summary.transfer)),
                    ("Decode", INDENT, summary.map(|summary| &summary.decode)),
                    ("Render", INDENT, summary.map(|summary| &summary.render)),
                    (
                        "Frame Time",
                        0.0,
                        summary.map(|summary| &summary.frame_time),
                    ),
                ];
                // The label column fits every row, shown or not, and the
                // arrows after "Latency" and "Audio", so toggling the parts
                // changes only the height.
                let gap = 4.0;
                let arrow = gap + READOUT_SIZE;
                let label = rows
                    .iter()
                    .map(|&(name, indent, _)| indent + text_width(ui, name))
                    .chain(["Volume", "Mute"].map(|name| INDENT + text_width(ui, name)))
                    .chain(["Latency", "Audio"].map(|name| text_width(ui, name) + arrow))
                    .fold(0.0, f32::max);
                let spacing = ui.spacing().item_spacing.x;
                // The audio figures, and the volume and mute values, which
                // fit every text they can show with the option as it is.
                let audio_figures_width = 2.0 * number
                    + text_width(ui, "ms buffer")
                    + text_width(ui, "underruns")
                    + 3.0 * spacing;
                let kinds: &[ControlKind] = if forced {
                    &[ControlKind::Software]
                } else {
                    &[platform::audio::EXTERNAL_CONTROL, ControlKind::Software]
                };
                let control_width = kinds
                    .iter()
                    .map(|&kind| control_text(kind, forced))
                    .chain(["-".into(), "unavailable".into()])
                    .map(|text| text_width(ui, &text))
                    .fold(0.0, f32::max);
                // The readout is as wide as the audio rows, shown or not, so
                // it keeps its width as a sound card comes and goes.
                ui.set_min_width(label + spacing + audio_figures_width.max(control_width));
                ui.horizontal(|ui| {
                    // Room for the label cell of the rows below and the item
                    // spacing after it.
                    ui.add_space(label + ui.spacing().item_spacing.x);
                    for name in ["avg", "99%", "max"] {
                        cell(ui, name, number, Align2::RIGHT_TOP, WEAK);
                    }
                });
                for (name, indent, spread) in rows {
                    if indent > 0.0 && !settings.stats_latency_expanded {
                        continue;
                    }
                    ui.horizontal(|ui| {
                        ui.add_space(indent);
                        let rect = cell(ui, name, label - indent, Align2::LEFT_TOP, WEAK);
                        if name == "Latency" {
                            let right = rect.left() + text_width(ui, name) + arrow;
                            toggle = Rect::from_min_max(rect.min, pos2(right, rect.bottom()));
                        }
                        for value in [
                            spread.map(|spread| spread.avg),
                            spread.map(|spread| spread.p99),
                            spread.map(|spread| spread.max),
                        ] {
                            cell(ui, &figure(value), number, Align2::RIGHT_TOP, TEXT);
                        }
                        if indent == 0.0 {
                            ui.label(RichText::new("ms").color(WEAK));
                        }
                    });
                }
                if audio.sound_card {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let rect = cell(ui, "Audio", label, Align2::LEFT_TOP, WEAK);
                        let right = rect.left() + text_width(ui, "Audio") + arrow;
                        audio_toggle =
                            Some(Rect::from_min_max(rect.min, pos2(right, rect.bottom())));
                        if audio.unavailable {
                            // The word takes the width of the figures it
                            // replaces, so the readout keeps its width.
                            cell(
                                ui,
                                "unavailable",
                                audio_figures_width,
                                Align2::LEFT_TOP,
                                WEAK,
                            );
                            return;
                        }
                        let depth = figure(audio_figures.map(|sample| sample.depth_ms));
                        cell(ui, &depth, number, Align2::RIGHT_TOP, TEXT);
                        ui.label(RichText::new("ms buffer").color(WEAK));
                        let underruns = audio_figures
                            .map_or_else(|| "-".into(), |sample| sample.underruns.to_string());
                        cell(ui, &underruns, number, Align2::RIGHT_TOP, TEXT);
                        ui.label(RichText::new("underruns").color(WEAK));
                    });
                    let kind = |external: bool| {
                        if external {
                            platform::audio::EXTERNAL_CONTROL
                        } else {
                            ControlKind::Software
                        }
                    };
                    let controls = [
                        ("Volume", kind(audio.level.is_some())),
                        ("Mute", kind(audio.input_muted.is_some())),
                    ];
                    for (name, kind) in controls
                        .into_iter()
                        .filter(|_| settings.stats_audio_expanded)
                    {
                        ui.horizontal(|ui| {
                            ui.add_space(INDENT);
                            cell(ui, name, label - INDENT, Align2::LEFT_TOP, WEAK);
                            // The controls are known once audio plays.
                            let (text, color) = if audio.unavailable {
                                ("unavailable".into(), WEAK)
                            } else if audio.figures.is_none() {
                                ("-".into(), TEXT)
                            } else {
                                (control_text(kind, forced), TEXT)
                            };
                            cell(ui, &text, control_width, Align2::LEFT_TOP, color);
                        });
                    }
                }
                // The graphs span the width of the text above them.
                let width = ui.min_rect().width();
                let samples = summary.map(|_| &stats.samples);
                let latency_top = summary.map(|summary| summary.latency_top);
                graph(ui, "Latency", width, latency_top, samples, |sample| {
                    sample.latency
                });
                // A steady signal sits at mid-height and a dropped frame reaches the top.
                let frame_top = (2000.0 / mode.fps()) as f32;
                graph(
                    ui,
                    "Frame Time",
                    width,
                    Some(frame_top),
                    samples,
                    |sample| sample.frame_time,
                );
            });
        });
    // The readout takes no input, so it never covers the controls and menus
    // around it. Only the "Latency" and "Audio" labels and the arrows after
    // them, in areas of their own drawn just above the readout, take clicks.
    let layer = readout.response.layer_id;
    let latency = arrow_toggle(
        ctx,
        "breakdown",
        toggle,
        settings.stats_latency_expanded,
        layer,
    );
    let audio = audio_toggle.is_some_and(|rect| {
        arrow_toggle(
            ctx,
            "audio_breakdown",
            rect,
            settings.stats_audio_expanded,
            layer,
        )
    });
    if latency {
        Some(Breakdown::Latency)
    } else if audio {
        Some(Breakdown::Audio)
    } else {
        None
    }
}

/// Covers a readout label in `rect` with a clickable area above the
/// readout's `layer`, draws the arrow at its right, pointing down while
/// `open`, and returns whether it was clicked.
fn arrow_toggle(ctx: &egui::Context, id: &str, rect: Rect, open: bool, layer: LayerId) -> bool {
    let toggle = egui::Area::new(Id::unique(id))
        .order(Order::Foreground)
        .fixed_pos(rect.min)
        .movable(false)
        .show(ctx, |ui| {
            let (rect, response) = ui.allocate_exact_size(rect.size(), Sense::click());
            // A drawn triangle, since the text font has its own glyphs at
            // the icon font's caret code points.
            let center = pos2(rect.right() - READOUT_SIZE / 2.0, rect.center().y);
            let mark = Rect::from_center_size(center, vec2(7.0, 7.0));
            let points = if open {
                vec![mark.left_top(), mark.right_top(), mark.center_bottom()]
            } else {
                vec![mark.left_top(), mark.right_center(), mark.left_bottom()]
            };
            let color = if response.hovered() { TEXT } else { WEAK };
            ui.painter()
                .add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
            response.clicked()
        });
    ctx.set_sublayer(layer, toggle.response.layer_id);
    toggle.inner
}

fn volume_slider(ui: &mut egui::Ui, volume: &mut f32, muted_on_connect: bool) -> egui::Response {
    // egui centers a slider on the pointer even for a stationary press
    // off-center on its thumb. Keep that grab silent until the pointer moves.
    let grab = ui.make_persistent_id("volume thumb");
    let holding_thumb = muted_on_connect && {
        let (press, position) = ui.input(|input| {
            let press = input.events.iter().rev().find_map(|event| match event {
                egui::Event::PointerButton {
                    pressed: true, pos, ..
                } => Some(*pos),
                _ => None,
            });
            (press, input.pointer.interact_pos())
        });
        if let Some(press) = press {
            let height = ui
                .spacing()
                .interact_size
                .y
                .max(ui.text_style_height(&TextStyle::Body));
            let radius = height / 2.5;
            let half_width = match ui.visuals().handle_shape {
                egui::style::HandleShape::Circle => radius,
                egui::style::HandleShape::Rect { aspect_ratio } => radius * aspect_ratio,
            };
            let center = ui.next_widget_position().x
                + half_width
                + *volume * (ui.spacing().slider_width - 2.0 * half_width);
            let origin = ((press.x - center).abs() <= half_width).then_some(press);
            ui.data_mut(|data| data.insert_temp(grab, origin));
        }
        let origin = ui
            .data(|data| data.get_temp::<Option<egui::Pos2>>(grab))
            .flatten();
        let stationary = origin.zip(position).is_some_and(|(a, b)| a.x == b.x);
        if !stationary || ui.input(|i| !i.pointer.any_down()) {
            ui.data_mut(|data| data.remove::<Option<egui::Pos2>>(grab));
        }
        stationary
    };
    let slider = if holding_thumb {
        Slider::from_get_set(0.0..=1.0, |_| f64::from(*volume))
    } else {
        Slider::new(volume, 0.0..=1.0)
    };
    ui.add(slider.show_value(false).trailing_fill(true))
}

/// What the readout says the volume or mute acts on.
fn control_text(kind: ControlKind, forced: bool) -> String {
    if forced {
        format!("{} (forced)", kind.name())
    } else {
        kind.name().into()
    }
}

/// A readout number with one decimal, or `-` while there is none.
fn figure(value: Option<f32>) -> String {
    value.map_or_else(|| "-".into(), |value| format!("{value:.1}"))
}

fn text_width(ui: &egui::Ui, text: &str) -> f32 {
    let font = FontId::proportional(READOUT_SIZE);
    let galley = ui.painter().layout_no_wrap(text.into(), font, TEXT);
    galley.size().x
}

/// Draws text placed by `anchor` in a cell of a fixed width, so the cells
/// around it stay put whatever the text, and returns the cell.
fn cell(ui: &mut egui::Ui, text: &str, width: f32, anchor: Align2, color: Color32) -> Rect {
    let font = FontId::proportional(READOUT_SIZE);
    let galley = ui.painter().layout_no_wrap(text.into(), font, color);
    let (rect, _) = ui.allocate_exact_size(vec2(width, galley.size().y), Sense::hover());
    let pos = anchor.align_size_within_rect(galley.size(), rect).min;
    ui.painter().galley(pos, galley, color);
    rect
}

/// Plots one value per frame across the statistics window, newest on the
/// right, scaled from zero to `top` and clipped there. Without a scale or
/// samples, it draws the empty box with its marks.
fn graph(
    ui: &mut egui::Ui,
    name: &str,
    width: f32,
    top: Option<f32>,
    samples: Option<&VecDeque<Sample>>,
    value: fn(&Sample) -> f32,
) {
    ui.add_space(4.0);
    section(ui, name);
    let (rect, _) = ui.allocate_exact_size(vec2(width, GRAPH_HEIGHT), Sense::hover());
    let painter = ui.painter_at(rect);
    let marks = ui.visuals().widgets.noninteractive.bg_stroke;
    painter.rect_filled(rect, 4, marks.color);
    painter.hline(rect.x_range(), rect.center().y, marks);
    let (Some(top), Some(samples)) = (top, samples) else {
        return;
    };
    let now = monotonic_now();
    let window = WINDOW.as_secs_f32();
    let points = samples
        .iter()
        .map(|sample| {
            let age = now.saturating_sub(sample.at).as_secs_f32() / window;
            pos2(
                rect.right() - age * rect.width(),
                rect.bottom() - (value(sample) / top).min(1.0) * rect.height(),
            )
        })
        .collect();
    painter.line(points, Stroke::new(1.0, ACCENT));
}

pub fn theme(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::empty();
    fonts.font_data.insert(
        "Inter".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/Inter-Regular.ttf"
        ))),
    );
    fonts.font_data.insert(
        ICON_FONT.into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/Phosphor-Regular.ttf"
        ))),
    );
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts.families.insert(family, vec!["Inter".into()]);
    }
    fonts
        .families
        .insert(FontFamily::Name(ICON_FONT.into()), vec![ICON_FONT.into()]);
    ctx.set_fonts(fonts);
    // Zoom shortcuts belong to the video, so egui never scales the interface.
    ctx.options_mut(|options| options.zoom_with_keyboard = false);
    if platform::SHELL == Shell::Mobile {
        ctx.options_mut(|options| options.input_options.max_click_dist = TAP_SLOP);
    }
    ctx.all_styles_mut(|style| {
        style.visuals = egui::Visuals::dark();
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(11.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Heading, FontId::proportional(18.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        style.spacing.item_spacing = vec2(4.0, 4.0);
        style.spacing.button_padding = vec2(10.0, 5.0);
        style.spacing.menu_margin = Margin::same(6);
        style.interaction.selectable_labels = false;
        let visuals = &mut style.visuals;
        visuals.panel_fill = SURFACE;
        visuals.window_fill = SURFACE;
        visuals.window_stroke = BORDER;
        visuals.window_corner_radius = CornerRadius::same(12);
        visuals.menu_corner_radius = CornerRadius::same(12);
        visuals.popup_shadow = SHADOW;
        visuals.selection.bg_fill = ACCENT.gamma_multiply(0.3);
        visuals.selection.stroke = Stroke::new(1.0, ACCENT);
        let widgets = &mut visuals.widgets;
        for state in [
            &mut widgets.noninteractive,
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
            &mut widgets.open,
        ] {
            state.corner_radius = CornerRadius::same(8);
            state.bg_stroke = Stroke::NONE;
            state.expansion = 0.0;
            state.fg_stroke.color = TEXT;
        }
        widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        widgets.hovered.weak_bg_fill = Color32::from_white_alpha(22);
        widgets.active.weak_bg_fill = Color32::from_white_alpha(36);
        widgets.open.weak_bg_fill = Color32::from_white_alpha(28);
        widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_white_alpha(16));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::ModeInterval;
    use egui::{Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase};

    #[test]
    fn wheel_follows_frame_hover_and_drag_follows_press_position() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(300.0, 240.0));
        let rect = Rect::from_min_max(pos2(0.0, 40.0), screen.max);
        let geometry = Geometry::new(Scale::Fill, [300, 200], [200, 200]).unwrap();
        let mut view = View::default();
        let mut input = VideoInput::default();
        let ctx = egui::Context::default();
        let mut pass = |events| {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut scrolled = 0.0;
            ctx.run_ui(raw, |root| {
                input.apply(root, rect, Some(geometry), &mut view, false);
                egui::Area::new(Id::unique("panel"))
                    .fixed_pos(pos2(220.0, 65.0))
                    .order(Order::Foreground)
                    .movable(false)
                    .show(root.ctx(), |ui| {
                        ui.set_max_height(110.0);
                        let area = egui::ScrollArea::vertical().show(ui, |ui| {
                            ui.allocate_space(vec2(60.0, 220.0));
                        });
                        scrolled = area.state.clamped_offset().y;
                    });
            })
            .drop_without_applying_deltas();
            (geometry.place(view), scrolled)
        };
        let wheel = |unit, y| Event::MouseWheel {
            unit,
            delta: vec2(0.0, y),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };

        pass(vec![]);
        pass(vec![]);
        let control = pos2(240.0, 90.0);
        let video = pos2(140.0, 140.0);
        let (zoomed, scrolled) = pass(vec![
            Event::PointerMoved(video),
            wheel(MouseWheelUnit::Line, 1.0),
        ]);
        let mut expected = View::default();
        let anchor = video - rect.min;
        geometry.zoom(&mut expected, 1.0, [anchor.x, anchor.y]);
        assert_eq!(zoomed, geometry.place(expected));
        assert_eq!(scrolled, 0.0);

        let (placed, scrolled) = pass(vec![
            Event::PointerMoved(video),
            wheel(MouseWheelUnit::Line, -1.0),
            Event::PointerMoved(control),
        ]);
        assert_eq!(placed, zoomed);
        assert!(scrolled > 0.0);

        let (smooth_zoom, panel_offset) = pass(vec![
            wheel(MouseWheelUnit::Point, 20.0),
            Event::PointerMoved(video),
        ]);
        geometry.scroll(&mut expected, 20.0, 40.0, [anchor.x, anchor.y]);
        assert_eq!(smooth_zoom, geometry.place(expected));
        assert_eq!(panel_offset, scrolled);

        let (placed, _) = pass(vec![
            Event::PointerMoved(pos2(140.0, 20.0)),
            wheel(MouseWheelUnit::Line, 1.0),
        ]);
        assert_eq!(placed, smooth_zoom);

        assert_eq!(
            pass(vec![button(control, true), Event::PointerMoved(video)]).0,
            smooth_zoom
        );
        let next = video + vec2(1.0, 1.0);
        assert_eq!(pass(vec![Event::PointerMoved(next)]).0, smooth_zoom);
        pass(vec![button(next, false)]);

        let (panned, _) = pass(vec![button(video, true), Event::PointerMoved(next)]);
        assert!((panned[0] - smooth_zoom[0] - 1.0).abs() < 1e-9);
        assert!((panned[1] - smooth_zoom[1] - 1.0).abs() < 1e-9);
        let (panned_over_panel, _) =
            pass(vec![Event::PointerMoved(control), button(control, false)]);
        assert!(panned_over_panel[0] > panned[0]);
        assert!(panned_over_panel[1] < panned[1]);

        let (zoomed, _) = pass(vec![
            Event::PointerMoved(video),
            Event::WindowFocused(false),
            wheel(MouseWheelUnit::Line, 1.0),
        ]);
        assert!(zoomed[2] > panned_over_panel[2]);
        assert_eq!(
            pass(vec![Event::PointerGone, wheel(MouseWheelUnit::Line, 1.0)]).0,
            zoomed
        );
    }

    fn touch(id: u64, phase: TouchPhase, pos: egui::Pos2) -> Event {
        Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(id),
            phase,
            pos,
            force: None,
        }
    }

    fn press(pos: egui::Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    /// Runs each pass of events through `VideoInput` over a 300 by 200 point
    /// video below a 40 point header, and returns the view. From the second
    /// pass on, controls cover (100, 100) to (180, 140) as if they slid in
    /// when the first finger touched.
    fn touch_passes(geometry: Geometry, pinch: bool, passes: Vec<Vec<Event>>) -> View {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(300.0, 240.0));
        let rect = Rect::from_min_max(pos2(0.0, 40.0), screen.max);
        let mut view = View::default();
        let mut input = VideoInput::default();
        let ctx = egui::Context::default();
        for (pass, events) in passes.into_iter().enumerate() {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |root| {
                input.apply(root, rect, Some(geometry), &mut view, pinch);
                if pass > 0 {
                    egui::Area::new(Id::unique("bar"))
                        .fixed_pos(pos2(100.0, 100.0))
                        .order(Order::Foreground)
                        .show(root.ctx(), |ui| {
                            ui.allocate_space(vec2(80.0, 40.0));
                        });
                }
            })
            .drop_without_applying_deltas();
        }
        view
    }

    /// Touches as egui-winit reports them: the first finger, `id`, also
    /// drives the pointer, and the second, `id + 1`, lands once controls
    /// cover the first. egui hit-tests a new area from its second pass.
    fn land(id: u64, first: egui::Pos2, second: egui::Pos2) -> [Vec<Event>; 4] {
        [
            vec![
                touch(id, TouchPhase::Start, first),
                Event::PointerMoved(first),
                press(first, true),
            ],
            vec![],
            vec![],
            vec![touch(id + 1, TouchPhase::Start, second)],
        ]
    }

    /// Moves both fingers of a pinch, the first also moving the pointer.
    fn spread(ids: [u64; 2], to: [egui::Pos2; 2]) -> Vec<Event> {
        vec![
            touch(ids[0], TouchPhase::Move, to[0]),
            Event::PointerMoved(to[0]),
            touch(ids[1], TouchPhase::Move, to[1]),
        ]
    }

    /// Lifts both fingers, the pointer's first.
    fn lift(ids: [u64; 2], at: [egui::Pos2; 2]) -> Vec<Event> {
        vec![
            touch(ids[0], TouchPhase::End, at[0]),
            press(at[0], false),
            Event::PointerGone,
            touch(ids[1], TouchPhase::End, at[1]),
        ]
    }

    #[test]
    fn pinch_zooms_around_its_center_only_on_the_mobile_shell() {
        let geometry = Geometry::new(Scale::Fill, [300, 200], [200, 200]).unwrap();
        let first = pos2(140.0, 120.0);
        let second = pos2(140.0, 160.0);
        let pinch = |pinch| {
            let mut passes = land(0, first, second).to_vec();
            passes.push(spread([0, 1], [pos2(140.0, 100.0), pos2(140.0, 180.0)]));
            geometry.place(touch_passes(geometry, pinch, passes))
        };

        let mut expected = View::default();
        let center = pos2(140.0, 140.0) - pos2(0.0, 40.0);
        geometry.pinch(
            &mut expected,
            2.0,
            View::default(),
            2.0,
            [center.x, center.y],
        );
        assert_ne!(expected, View::default());
        assert_eq!(pinch(true), geometry.place(expected));
        let unzoomed = geometry.place(View::default());
        assert_eq!(pinch(false)[2..], unzoomed[2..]);
    }

    #[test]
    fn each_integer_pinch_snaps_from_the_view_it_starts_on() {
        // The video starts at twice its size, and pinching 1.7 times takes
        // it to three times. A later 2 times pinch from there takes it to
        // six times, where carrying on the first pinch would give seven.
        let geometry = Geometry::new(Scale::Integer, [300, 200], [100, 100]).unwrap();
        let width = |passes| geometry.place(touch_passes(geometry, true, passes))[2];
        let far = [pos2(140.0, 106.0), pos2(140.0, 174.0)];
        let mut first = land(0, pos2(140.0, 120.0), pos2(140.0, 160.0)).to_vec();
        first.push(spread([0, 1], far));
        assert_eq!(width(first.clone()), 300.0);

        // The next pinch lands clear of the controls.
        let mut again = first.clone();
        again.push(lift([0, 1], far));
        again.extend(land(2, pos2(40.0, 150.0), pos2(40.0, 190.0)));
        again.push(spread([2, 3], [pos2(40.0, 130.0), pos2(40.0, 210.0)]));
        assert_eq!(width(again), 600.0);

        // A finger that lifts and another that lands in the same pass start
        // a new pinch as well.
        let mut replaced = first;
        replaced.push(vec![
            touch(1, TouchPhase::End, far[1]),
            touch(4, TouchPhase::Start, pos2(140.0, 146.0)),
        ]);
        replaced.push(spread([0, 4], [far[0], pos2(140.0, 186.0)]));
        assert_eq!(width(replaced), 600.0);
    }

    #[test]
    fn a_finger_moved_with_another_lifting_in_the_same_pass_does_not_pan() {
        let geometry = Geometry::new(Scale::Fill, [300, 200], [200, 200]).unwrap();
        let first = pos2(140.0, 120.0);
        let moved = pos2(140.0, 90.0);
        let mut passes = land(0, first, pos2(140.0, 160.0)).to_vec();
        passes.push(vec![
            touch(0, TouchPhase::Move, moved),
            Event::PointerMoved(moved),
            touch(1, TouchPhase::End, pos2(140.0, 160.0)),
        ]);
        assert_eq!(
            touch_passes(geometry, true, passes.clone()),
            View::default()
        );

        // The finger left down pans again.
        let next = moved + vec2(0.0, 10.0);
        passes.push(vec![
            touch(0, TouchPhase::Move, next),
            Event::PointerMoved(next),
        ]);
        let mut expected = View::default();
        geometry.pan(&mut expected, [0.0, 10.0]);
        assert_ne!(expected, View::default());
        assert_eq!(touch_passes(geometry, true, passes), expected);
    }

    #[test]
    fn surviving_finger_pans_after_the_pointer_disappears() {
        let geometry = Geometry::new(Scale::Fill, [300, 200], [200, 200]).unwrap();
        let first = pos2(60.0, 160.0);
        let second = pos2(60.0, 180.0);
        let mut passes = land(0, first, second).to_vec();
        passes.push(vec![
            touch(0, TouchPhase::End, first),
            press(first, false),
            Event::PointerGone,
        ]);
        let next = second + vec2(0.0, 8.0);
        passes.push(vec![
            touch(1, TouchPhase::Move, next),
            Event::PointerMoved(next),
        ]);
        let mut expected = View::default();
        geometry.pan(&mut expected, [0.0, 8.0]);
        assert_eq!(touch_passes(geometry, true, passes), expected);
    }

    #[test]
    fn a_third_finger_over_controls_prevents_video_zoom() {
        let geometry = Geometry::new(Scale::Fill, [300, 200], [200, 200]).unwrap();
        let mut passes = land(0, pos2(40.0, 160.0), pos2(60.0, 190.0)).to_vec();
        passes.push(vec![touch(2, TouchPhase::Start, pos2(140.0, 120.0))]);
        passes.push(spread([0, 1], [pos2(30.0, 150.0), pos2(75.0, 210.0)]));
        assert_eq!(touch_passes(geometry, true, passes), View::default());
    }

    #[test]
    fn reused_touch_id_still_pans_as_one_finger() {
        let geometry = Geometry::new(Scale::Fill, [300, 200], [200, 200]).unwrap();
        let point = pos2(20.0, 100.0);
        let passes = vec![
            vec![touch(0, TouchPhase::Start, point)],
            vec![touch(0, TouchPhase::Start, point)],
            vec![touch(0, TouchPhase::Move, point + vec2(0.0, 8.0))],
        ];
        let mut expected = View::default();
        geometry.pan(&mut expected, [0.0, 8.0]);
        assert_eq!(touch_passes(geometry, true, passes), expected);
    }

    fn test_ui() -> Ui {
        let (commands, _) = std::sync::mpsc::channel();
        let (scan, _) = std::sync::mpsc::sync_channel(1);
        let (save, _) = std::sync::mpsc::channel();
        let (inhibition, _) = std::sync::mpsc::channel();
        Ui::new(commands, scan, Settings::default(), save, inhibition)
    }

    #[test]
    fn grabbing_the_muted_slider_thumb_only_changes_volume_after_movement() {
        for button in [egui::PointerButton::Primary, egui::PointerButton::Secondary] {
            let ctx = egui::Context::default();
            let pass = |events, mut level| {
                let mut rect = Rect::NOTHING;
                ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        ui.horizontal(|ui| {
                            rect = volume_slider(ui, &mut level, true).rect;
                        });
                    },
                )
                .drop_without_applying_deltas();
                (rect, level)
            };
            let thumb = pass(vec![], 0.5).0.center() + vec2(3.0, 0.0);
            let press = |pos, pressed| egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            };
            assert_eq!(
                pass(
                    vec![egui::Event::PointerMoved(thumb), press(thumb, true)],
                    0.5
                )
                .1,
                0.5
            );
            // A system volume change can move the thumb under a stationary pointer.
            assert_eq!(pass(vec![], 0.1).1, 0.1);
            assert_eq!(pass(vec![press(thumb, false)], 0.1).1, 0.1);
            let moved = thumb + vec2(2.0, 0.0);
            assert!(
                pass(
                    vec![press(thumb, true), egui::Event::PointerMoved(moved)],
                    0.5
                )
                .1 > 0.5
            );
            pass(vec![press(moved, false)], 0.5);
            assert_eq!(pass(vec![press(thumb, true)], 0.5).1, 0.5);
            assert!(
                pass(
                    vec![egui::Event::PointerMoved(thumb + vec2(12.0, 0.0))],
                    0.5
                )
                .1 > 0.5
            );
        }
    }

    #[test]
    fn control_text_names_the_kind_and_marks_forcing() {
        assert_eq!(control_text(ControlKind::System, false), "system");
        assert_eq!(control_text(ControlKind::Hardware, false), "hardware");
        assert_eq!(
            control_text(ControlKind::Software, true),
            "software (forced)"
        );
    }

    fn blocked_ui() -> Ui {
        Ui::blocked(LoadError {
            path: "config.toml".into(),
            detail: "Line 1, column 20: invalid basic string, expected `\"`".into(),
        })
    }

    #[test]
    fn open_menu_grows_when_items_or_window_height_increase() {
        let ctx = egui::Context::default();
        theme(&ctx);
        let menu_height = |height, rows| {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, height));
            let mut popup = Id::NULL;
            for _ in 0..2 {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |root| {
                        popup = root.next_auto_id().with("popup");
                        if !Popup::is_id_open(&ctx, popup) {
                            Popup::open_id(&ctx, popup);
                        }
                        assert!(icon_menu(root, icon::ARROW_SQUARE_IN, |ui, _| {
                            for index in 0..rows {
                                ui.label(format!("Source {index}"));
                            }
                        }));
                    },
                )
                .drop_without_applying_deltas();
            }
            let rect = ctx.memory(|memory| memory.area_rect(popup)).unwrap();
            assert!(screen.contains_rect(rect), "{rect:?} in {screen:?}");
            rect.height()
        };
        let one = menu_height(360.0, 1);
        let many = menu_height(360.0, 40);
        let taller = menu_height(720.0, 40);
        assert!(many > one * 3.0, "{one} -> {many}");
        assert!(taller > many * 1.5, "{many} -> {taller}");
    }

    #[test]
    fn trays_wrap_only_when_their_labels_need_more_room() {
        let ctx = egui::Context::default();
        theme(&ctx);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let width = PANEL_WIDTH - 2.0 * PANEL_PADDING;
            let rotations = Rotation::ALL.map(Rotation::label);
            for (labels, wraps) in [
                (&["Fit", "Fill 800%", "Stretch", "Integer", "1:1"][..], true),
                (&["Fit", "Fill", "Stretch", "Integer", "1:1"][..], false),
                (&rotations[..], false),
            ] {
                let rect = ui
                    .scope(|ui| segments(ui, labels, Some(1), width))
                    .response
                    .rect;
                assert!((rect.width() - width).abs() <= 1.0, "{labels:?}: {rect:?}");
                assert_eq!(
                    rect.height() > ROW_HEIGHT + 1.0,
                    wraps,
                    "{labels:?}: {rect:?}"
                );
            }
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn settings_error_starts_centred_under_the_header_at_any_size() {
        let mut ui = blocked_ui();
        let ctx = egui::Context::default();
        theme(&ctx);
        for (size, top) in [
            (vec2(1280.0, 900.0), HEADER_HEIGHT),
            (vec2(640.0, 360.0), HEADER_HEIGHT),
            (vec2(240.0, 180.0), 0.0),
            (vec2(1280.0, 900.0), HEADER_HEIGHT),
        ] {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
            let backdrop = screen.with_min_y(top);
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |root| ui.settings_error(root.ctx(), top),
            )
            .drop_without_applying_deltas();
            let dialog = ctx
                .memory(|memory| memory.area_rect(Id::unique("settings_error")))
                .unwrap();
            assert!(
                dialog.center().distance(backdrop.center()) <= 1.0,
                "{dialog:?} in {backdrop:?}"
            );
            assert!(backdrop.contains_rect(dialog), "{dialog:?} in {backdrop:?}");
        }
    }

    #[test]
    fn settings_error_keeps_input_from_all_but_the_header() {
        let mut ui = blocked_ui();
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 360.0));
        let header = Rect::from_min_size(pos2(600.0, 5.0), vec2(30.0, 30.0));
        let body = Rect::from_min_size(pos2(5.0, 320.0), vec2(30.0, 30.0));
        let mut pass = |events| {
            let mut clicked = [false; 2];
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |root| {
                    for (rect, clicked) in [header, body].into_iter().zip(&mut clicked) {
                        *clicked = root.put(rect, Button::new("")).clicked();
                    }
                    ui.settings_error(root.ctx(), HEADER_HEIGHT);
                },
            )
            .drop_without_applying_deltas();
            clicked
        };
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        pass(vec![]);
        for (rect, expected) in [(header, [true, false]), (body, [false, false])] {
            let pos = rect.center();
            pass(vec![egui::Event::PointerMoved(pos)]);
            pass(vec![press(pos, true)]);
            assert_eq!(pass(vec![press(pos, false)]), expected);
        }
        assert!(!ui.quit && !ui.continue_with_defaults);
    }

    #[test]
    fn settings_error_buttons_alone_take_keyboard_focus() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 360.0));
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        for (tabs, continued) in [(1, false), (2, true), (3, false)] {
            let mut ui = blocked_ui();
            let ctx = egui::Context::default();
            let mut pass = |events| {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |root| {
                        // An icon button stands in for the header's window
                        // buttons.
                        assert!(!close_button(root, Sense::CLICK).clicked());
                        ui.settings_error(root.ctx(), HEADER_HEIGHT);
                    },
                )
                .drop_without_applying_deltas();
            };
            pass(vec![]);
            for _ in 0..tabs {
                pass(vec![key(egui::Key::Tab)]);
                pass(vec![]);
            }
            pass(vec![key(egui::Key::Enter)]);
            assert_eq!(
                (ui.continue_with_defaults, ui.quit),
                (continued, !continued),
                "{tabs} tabs"
            );
        }
    }

    fn key(key: egui::Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// Presses each key in a pass of its own over `contents`, with a pass
    /// after it for focus that egui moves one pass late.
    fn type_keys(ctx: &egui::Context, keys: &[egui::Key], mut contents: impl FnMut(&mut egui::Ui)) {
        for &pressed in keys {
            for events in [vec![key(pressed, Modifiers::NONE)], vec![]] {
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 360.0))),
                    events,
                    ..Default::default()
                };
                ctx.run_ui(raw, &mut contents)
                    .drop_without_applying_deltas();
            }
        }
    }

    /// An interface with two sources, the first open with two modes, and the
    /// commands it sends.
    fn ui_with_sources() -> (Ui, mpsc::Receiver<Command>) {
        let (commands, sent) = mpsc::channel();
        let mut ui = Ui::new(
            commands,
            mpsc::sync_channel(1).0,
            Settings::default(),
            mpsc::channel().0,
            mpsc::channel().0,
        );
        let devices = ["First", "Second"].map(|name| Source {
            id: name.into(),
            name: name.into(),
        });
        let modes = [60, 30].map(|denominator| Mode {
            pixel: crate::decode::PixelFormat::Mjpeg,
            width: 1920,
            height: 1080,
            interval: ModeInterval {
                numerator: 1,
                denominator,
            },
        });
        ui.set_status(Status {
            device: Some(devices[0].clone()),
            devices: devices.into(),
            mode: Some(modes[0]),
            modes: modes.into(),
            ..Default::default()
        });
        (ui, sent)
    }

    #[test]
    fn the_keyboard_picks_a_source_and_a_mode_from_the_menus() {
        use egui::Key::{ArrowDown, ArrowRight, Enter, Space, Tab};
        let (mut ui, sent) = ui_with_sources();
        let audio = Audio::new(0.0, true, false).unwrap();
        let ctx = egui::Context::default();
        theme(&ctx);
        // The pointer rests on the source button throughout.
        ctx.run_ui(
            egui::RawInput {
                events: vec![Event::PointerMoved(pos2(20.0, 20.0))],
                ..Default::default()
            },
            |root| {
                ui.header_menus(root, &audio, None);
            },
        )
        .drop_without_applying_deltas();
        let mut type_keys = |keys: &[_]| {
            type_keys(&ctx, keys, |root| {
                ui.header_menus(root, &audio, None);
            });
        };

        type_keys(&[Tab, Enter, ArrowDown, ArrowDown, Enter]);
        assert!(matches!(sent.try_recv(), Ok(Command::Device(source)) if source.name == "Second"));
        assert!(!Popup::is_any_open(&ctx));

        // Focus is back on the source button, next to the mode button.
        type_keys(&[Tab, Space, ArrowDown, ArrowRight, ArrowDown, Enter]);
        assert!(matches!(
            sent.try_recv(),
            Ok(Command::Mode(_, mode)) if mode.interval.denominator == 30
        ));
        assert!(!Popup::is_any_open(&ctx));
        assert!(focused(&ctx).is_some());

        // So is focus in a menu that closes for another reason.
        type_keys(&[Enter, ArrowDown]);
        assert!(Popup::is_any_open(&ctx));
        let inside = focused(&ctx).unwrap().layer_id;
        Popup::close_all(&ctx);
        type_keys(&[egui::Key::F35]);
        assert!(focused(&ctx).is_some_and(|focus| focus.layer_id != inside));
    }

    #[test]
    fn the_keyboard_mutes_and_saves_the_volume() {
        let (save, saved) = mpsc::channel();
        let mut ui = test_ui();
        ui.save = save;
        ui.settings.audio_software_volume = 0.5;
        let audio = Audio::new(0.5, false, false).unwrap();
        let ctx = egui::Context::default();
        let mut type_keys = |keys: &[_]| {
            type_keys(&ctx, keys, |root| {
                root.horizontal(|root| ui.audio_controls(root, &audio, VOLUME_WIDTH, false));
            });
        };
        type_keys(&[egui::Key::Tab, egui::Key::Space]);
        assert!(saved.try_recv().unwrap().audio_software_muted);
        type_keys(&[egui::Key::Tab, egui::Key::ArrowRight]);
        let settings = saved.try_recv().unwrap();
        assert!(!settings.audio_software_muted);
        assert!(settings.audio_software_volume > 0.5);
    }

    #[test]
    fn the_copy_button_tells_a_click_from_a_key() {
        let mut ui = test_ui();
        let ctx = egui::Context::default();
        theme(&ctx);
        type_keys(&ctx, &[egui::Key::Tab, egui::Key::Enter], |root| {
            ui.copy_button(root, true);
        });
        assert_eq!(ui.copy.take(), Some(CopyInput::Keyboard));
        let pos = focused(&ctx).unwrap().rect.center();
        for events in [
            vec![Event::PointerMoved(pos)],
            vec![press(pos, true)],
            vec![press(pos, false)],
        ] {
            let raw = egui::RawInput {
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |root| ui.copy_button(root, true))
                .drop_without_applying_deltas();
        }
        assert_eq!(ui.copy, Some(CopyInput::Pointer));
    }

    #[test]
    fn one_pass_per_activation_copies_once_before_focus_leaves() {
        let mut ui = test_ui();
        let ctx = egui::Context::default();
        theme(&ctx);
        let mut pass = |focused, events| {
            let raw = egui::RawInput {
                focused,
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |root| ui.copy_button(root, true))
                .drop_without_applying_deltas();
            ui.copy.take()
        };
        let unfocus = || vec![Event::WindowFocused(false)];

        // Enter follows Tab with no pass between them.
        assert_eq!(pass(true, vec![]), None);
        assert_eq!(pass(true, vec![key(egui::Key::Tab, Modifiers::NONE)]), None);
        for activate in [egui::Key::Enter, egui::Key::Space] {
            let copy = pass(true, vec![key(activate, Modifiers::NONE)]);
            assert_eq!(copy, Some(CopyInput::Keyboard));
            assert_eq!(pass(false, unfocus()), None);
            assert_eq!(pass(true, vec![Event::WindowFocused(true)]), None);
        }

        // A slow stream leaves a whole click or tap waiting for one pass.
        let pos = focused(&ctx).unwrap().rect.center();
        let click = vec![
            Event::PointerMoved(pos),
            press(pos, true),
            press(pos, false),
        ];
        let tap = [click.clone(), vec![Event::PointerGone]].concat();
        for events in [click, tap] {
            assert_eq!(pass(true, events), Some(CopyInput::Pointer));
            assert_eq!(pass(false, unfocus()), None);
        }
    }

    #[test]
    fn escape_leaves_fullscreen_before_it_ends_keyboard_navigation() {
        let mut ui = test_ui();
        let ctx = egui::Context::default();
        type_keys(&ctx, &[egui::Key::Tab], |root| ui.copy_button(root, true));
        let popup = Id::unique("menu");
        Popup::open_id(&ctx, popup);
        ui.panel = true;
        ui.navigating = true;
        let mut escape = |fullscreen| {
            let mut left = false;
            let handled = ui.escape_from(&ctx, fullscreen, || left = true);
            (handled, left, Popup::is_any_open(&ctx), ui.panel)
        };
        assert_eq!(escape(true), (true, false, false, true));
        assert_eq!(escape(true), (true, false, false, false));
        // `navigating` still says a control has focus, as on a bar button.
        assert_eq!(escape(true), (true, true, false, false));

        type_keys(&ctx, &[egui::Key::Tab], |root| ui.copy_button(root, true));
        assert!(focused(&ctx).is_some());
        ui.navigating = true;
        assert!(ui.escape_from(&ctx, false, || panic!("not fullscreen")));
        assert!(focused(&ctx).is_none());
        ui.navigating = false;
        assert!(!ui.escape_from(&ctx, false, || panic!("not fullscreen")));
    }

    #[test]
    fn keyboard_focus_scrolls_the_panel_in_both_directions() {
        let (mut ui, _) = ui_with_sources();
        let audio = Audio::new(0.0, true, false).unwrap();
        let ctx = egui::Context::default();
        theme(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 360.0));
        let mut ringed = false;
        let mut pass = |events| {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |root| {
                ui.panel(root.ctx(), 1.0, &audio, None, None);
                ringed = focus_ring(root.ctx());
            })
            .drop_without_applying_deltas();
            ringed
        };
        assert!(!pass(vec![]));
        let mut seen = std::collections::HashSet::new();
        for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
            for _ in 0..12 {
                pass(vec![key(egui::Key::Tab, modifiers)]);
                // The panel scrolls over a few passes.
                for _ in 0..30 {
                    assert!(pass(vec![]));
                }
                let focus = focused(&ctx).unwrap();
                assert!(
                    focus.interact_rect.height() > focus.rect.height() - 1.0,
                    "{focus:?}"
                );
                seen.insert(focus.id);
            }
        }
        assert!(seen.len() >= 12, "{}", seen.len());
    }

    #[test]
    fn keyboard_focus_keeps_the_immersive_controls_up() {
        let mut ui = test_ui();
        ui.last_activity = Instant::now().checked_sub(HIDE_AFTER).unwrap();
        ui.navigating = true;
        assert!(ui.awake());
        ui.navigating = false;
        assert!(!ui.awake());
    }

    #[test]
    fn a_diagnostic_shows_until_video_recovers() {
        let (mut ui, _) = ui_with_sources();
        let good = ui.status.clone();
        assert_eq!(ui.status_message, None);
        ui.set_status(Status {
            diagnostic: Some(crate::capture::Diagnostic::CannotDecodeVideo),
            ..good.clone()
        });
        assert_eq!(ui.status_message, Some("Cannot Decode Video"));
        ui.set_status(good);
        assert_eq!(ui.status_message, None);
        ui.set_status(Status::default());
        assert_eq!(ui.status_message, Some("No Signal"));
    }

    #[test]
    fn controls_held_by_a_settings_error_dim_once() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |root| {
            let disabled = root
                .add_enabled_ui(false, |ui| ui.painter().opacity())
                .inner;
            root.scope(|ui| {
                hold_for_settings_error(ui);
                assert_eq!(ui.painter().opacity(), disabled);
                let nested = ui.add_enabled_ui(false, |ui| ui.painter().opacity());
                assert_eq!(nested.inner, disabled);
            });
            let nested = root
                .add_enabled_ui(false, |ui| {
                    ui.add_enabled_ui(false, |ui| ui.painter().opacity()).inner
                })
                .inner;
            assert!(nested < disabled);
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn settings_error_keeps_the_immersive_controls_up() {
        let mut ui = blocked_ui();
        ui.last_activity -= 2 * HIDE_AFTER;
        assert!(ui.awake());
        ui.settings_error = None;
        assert!(!ui.awake());
    }

    #[test]
    fn portrait_panel_stays_above_the_mobile_bar() {
        let mut ui = test_ui();
        ui.shell = Shell::Mobile;
        let ctx = egui::Context::default();
        let audio = Audio::new(0.0, true, false).unwrap();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(320.0, 440.0));
        let bar = Rect::from_min_size(pos2(12.0, 370.0), vec2(90.0, 50.0));
        for _ in 0..2 {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |root| {
                    let panel = ui.panel(root.ctx(), 1.0, &audio, None, Some(bar));
                    assert!(panel.bottom() <= bar.top(), "{panel:?}");
                },
            )
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn forgetting_input_keeps_the_view() {
        let mut ui = test_ui();
        let geometry = Geometry::new(Scale::Fill, [300, 200], [200, 200]).unwrap();
        geometry.zoom(&mut ui.view, 1.0, geometry.center());
        let view = ui.view;
        ui.video_input = VideoInput {
            pointer: Some(pos2(10.0, 20.0)),
            dragging: true,
            touches: vec![
                (egui::TouchId(0), true, pos2(20.0, 20.0)),
                (egui::TouchId(1), true, pos2(25.0, 20.0)),
            ],
            gesture: Some((true, View::default(), 2.0)),
            multi_touch: true,
        };
        ui.forget_input();
        assert_eq!(ui.video_input.pointer, None);
        assert!(!ui.video_input.dragging);
        assert!(ui.video_input.touches.is_empty());
        assert_eq!(ui.video_input.gesture, None);
        assert_eq!(ui.view, view);
    }

    #[test]
    fn controls_float_over_the_video_by_shell_layout_and_fullscreen() {
        let mut ui = test_ui();
        for (shell, layout, fullscreen, immersive) in [
            (Shell::Custom, Layout::Framed, false, false),
            (Shell::Custom, Layout::Immersive, false, true),
            (Shell::Custom, Layout::Framed, true, true),
            (Shell::Native, Layout::Framed, false, false),
            (Shell::Native, Layout::Immersive, false, false),
            (Shell::Native, Layout::Framed, true, true),
            (Shell::Mobile, Layout::Framed, false, true),
        ] {
            ui.shell = shell;
            ui.settings.window_layout = layout;
            assert_eq!(
                ui.immersive(fullscreen),
                immersive,
                "{shell:?} {layout:?} fullscreen {fullscreen}"
            );
        }
    }

    #[test]
    fn a_touch_shows_the_controls_only_on_the_mobile_shell() {
        for (shell, wakes) in [
            (Shell::Custom, false),
            (Shell::Native, false),
            (Shell::Mobile, true),
        ] {
            let mut ui = test_ui();
            ui.shell = shell;
            ui.last_activity = Instant::now().checked_sub(HIDE_AFTER).unwrap();
            assert!(!ui.awake());
            ui.touched();
            assert_eq!(ui.awake(), wakes, "{shell:?}");
        }
    }

    #[test]
    fn an_open_panel_keeps_the_controls_shown_until_it_closes() {
        let mut ui = test_ui();
        ui.last_activity = Instant::now().checked_sub(HIDE_AFTER).unwrap();
        ui.panel = true;
        assert!(ui.awake());
        ui.panel = false;
        assert!(!ui.awake());
    }

    #[test]
    fn interleaved_formats_get_one_column_each() {
        use crate::decode::PixelFormat::{Mjpeg, Nv12, Yuyv};
        let mode = |pixel, width, denominator| Mode {
            pixel,
            width,
            height: 100,
            interval: ModeInterval {
                numerator: 1,
                denominator,
            },
        };
        let modes = [
            mode(Nv12, 100, 30),
            mode(Mjpeg, 100, 30),
            mode(Yuyv, 200, 30),
            mode(Nv12, 100, 60),
            mode(Mjpeg, 100, 60),
        ];
        assert_eq!(formats(&modes, [100, 100]), vec![Nv12, Mjpeg]);
        assert_eq!(formats(&modes, [200, 100]), vec![Yuyv]);
    }

    #[test]
    fn interleaved_sizes_of_equal_area_are_listed_once() {
        use crate::decode::PixelFormat::{Mjpeg, Nv12};
        let mode = |pixel, [width, height]: [u32; 2]| Mode {
            pixel,
            width,
            height,
            interval: ModeInterval {
                numerator: 1,
                denominator: 60,
            },
        };
        let (landscape, portrait) = ([1920, 1080], [1080, 1920]);
        let modes = [
            mode(Nv12, landscape),
            mode(Nv12, portrait),
            mode(Mjpeg, landscape),
            mode(Mjpeg, portrait),
            mode(Mjpeg, [3840, 2160]),
        ];
        assert_eq!(sizes(&modes), vec![[3840, 2160], landscape, portrait]);
        for size in [landscape, portrait] {
            assert_eq!(formats(&modes, size), vec![Nv12, Mjpeg]);
        }
    }

    #[test]
    fn view_resets_only_when_the_capture_device_or_mode_changes() {
        let (commands, _) = std::sync::mpsc::channel();
        let (scan, _) = std::sync::mpsc::sync_channel(1);
        let (save, _) = std::sync::mpsc::channel();
        let (inhibition, _) = std::sync::mpsc::channel();
        let mut ui = Ui::new(commands, scan, Settings::default(), save, inhibition);
        let device = Source {
            id: "capture".into(),
            name: "Capture".into(),
        };
        let mode = Mode {
            pixel: crate::decode::PixelFormat::Mjpeg,
            width: 100,
            height: 100,
            interval: ModeInterval {
                numerator: 1,
                denominator: 60,
            },
        };
        let geometry = Geometry::new(Scale::Fill, [100; 2], [100; 2]).unwrap();
        let active = Status {
            device: Some(device.clone()),
            mode: Some(mode),
            ..Default::default()
        };
        ui.set_status(active.clone());
        geometry.zoom(&mut ui.view, 1.0, geometry.center());
        geometry.pan(&mut ui.view, [1.0, 1.0]);
        let view = ui.view;

        ui.set_status(Status::default());
        assert_eq!(ui.view, view);
        ui.set_status(Status {
            mode: None,
            ..active.clone()
        });
        assert_eq!(ui.view, view);
        ui.set_status(active.clone());
        assert_eq!(ui.view, view);

        ui.set_status(Status {
            mode: Some(Mode { width: 200, ..mode }),
            ..active.clone()
        });
        assert_eq!(ui.view, View::default());
        ui.view = view;
        ui.set_status(Status {
            device: Some(Source {
                name: "Other capture".into(),
                ..device
            }),
            mode: None,
            ..active
        });
        assert_eq!(ui.view, View::default());
    }

    #[test]
    fn screen_blanking_is_inhibited_whenever_the_option_is_on() {
        let (commands, _) = std::sync::mpsc::channel();
        let (scan, _) = std::sync::mpsc::sync_channel(1);
        let (save, _) = std::sync::mpsc::channel();
        let (inhibition, states) = std::sync::mpsc::channel();
        let mut ui = Ui::new(commands, scan, Settings::default(), save, inhibition);
        assert_eq!(states.try_recv(), Ok(true));
        ui.set_status(Status::default());
        assert!(states.try_recv().is_err());
        ui.settings.keep_screen_awake = false;
        ui.update_inhibition();
        assert_eq!(states.try_recv(), Ok(false));
    }
}
