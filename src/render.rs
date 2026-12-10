use std::collections::VecDeque;
use std::error::Error;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use egui_wgpu::ScreenDescriptor;
use wgpu::*;
use winit::dpi::PhysicalSize;
use winit::event::{TouchPhase, WindowEvent};
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

use crate::audio::{Audio, Figures};
use crate::capture::{Event, Frame, Inbox, Mode};
use crate::decode::{Color, Layout, LayoutKind};
use crate::orientation::Orientation;
use crate::platform::{self, monotonic_now};
use crate::scale;
use crate::ui::{Ui, video_area};

/// How long after the latest frame the video counts as live. While it is
/// live, frame arrival drives redraws and the interface requests none.
const LIVE: Duration = Duration::from_millis(100);
/// Redraw interval for animations when no video arrives.
const ANIMATION_FRAME: Duration = Duration::from_millis(8);
const SURFACE_RETRY: Duration = Duration::from_millis(100);
const ORIENTATION_OFFSET: u64 = 32;
const CROP_OFFSET: u64 = ORIENTATION_OFFSET + 16;
const FULL_CROP: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

pub struct Renderer {
    pub window: Arc<Window>,
    instance: Instance,
    surface: Option<Surface<'static>>,
    config: SurfaceConfiguration,
    size: PhysicalSize<u32>,
    device: Device,
    device_loss: Arc<OnceLock<String>>,
    queue: Queue,
    pipeline: RenderPipeline,
    corners: RenderPipeline,
    sampler: Sampler,
    uniform: Buffer,
    orientation: Option<Orientation>,
    video: Option<Video>,
    egui: egui_winit::State,
    /// The touch egui treats as the pointer.
    pointer_touch: Option<u64>,
    /// Whether the interface handled input in a pass that painted nothing.
    unpainted: bool,
    overlay: egui_wgpu::Renderer,
    stats: Stats,
    last_frame: Option<Instant>,
    /// Whether the window's corners are rounded.
    rounded: bool,
    /// Whether a frame has reached the surface.
    pub presented: bool,
}

struct Video {
    layout: Layout,
    textures: [Option<Texture>; 3],
    bindings: BindGroup,
    mode: Mode,
    color: Color,
}

/// The oriented frame rendered at capture resolution into a buffer the
/// clipboard thread maps once the GPU finishes.
pub struct Snapshot {
    pub device: Device,
    device_loss: Arc<OnceLock<String>>,
    pub buffer: Buffer,
    pub width: u32,
    pub height: u32,
    /// Bytes per row in `buffer`, padded to the copy alignment.
    pub stride: u32,
    pub bgra: bool,
}

impl Snapshot {
    pub fn read_rgba(self, stop: &AtomicBool) -> Result<Vec<u8>, Box<dyn Error>> {
        let slice = self.buffer.slice(..);
        let (mapped, map_result) = mpsc::channel();
        slice.map_async(MapMode::Read, move |result| {
            let _ = mapped.send(result);
        });
        // Polls without waiting, since a waiting poll holds the device lock that
        // presenting a frame needs.
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err("clipboard is closed".into());
            }
            with_device(&self.device_loss, || self.device.poll(PollType::Poll))??;
            if let Ok(result) = map_result.try_recv() {
                result?;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let row = self.width as usize * 4;
        let mut bytes = Vec::with_capacity(row * self.height as usize);
        for line in slice.get_mapped_range()?.chunks(self.stride as usize) {
            bytes.extend_from_slice(&line[..row]);
        }
        if self.bgra {
            for pixel in bytes.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        Ok(bytes)
    }

    #[cfg(not(target_os = "windows"))]
    pub fn encode_png(self, stop: &AtomicBool) -> Result<Vec<u8>, Box<dyn Error>> {
        let (width, height) = (self.width, self.height);
        let bytes = self.read_rgba(stop)?;
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fastest);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&bytes)?;
        writer.finish()?;
        Ok(png)
    }
}

/// How far back the statistics reach.
pub const WINDOW: Duration = Duration::from_secs(5);
/// How long after the latest frame the readout's figures count as stale.
pub const STALE: Duration = Duration::from_secs(1);

/// Timing of one presented frame, in milliseconds. Transfer, decode, and
/// render add up to the latency.
pub struct Sample {
    /// When the present call was made, on the monotonic clock.
    pub at: Duration,
    /// Time from capture to the present call.
    pub latency: f32,
    /// Time from capture until the capture thread dequeues the buffer.
    pub transfer: f32,
    /// Time from the dequeue until the frame is ready for the renderer.
    pub decode: f32,
    /// Time from then until the present call.
    pub render: f32,
    /// Time since the previous frame's present call.
    pub frame_time: f32,
}

/// Average, 99th percentile, and maximum of a measure over the window.
pub struct Spread {
    pub avg: f32,
    pub p99: f32,
    pub max: f32,
}

impl Spread {
    /// Sorts `values` and summarizes them.
    fn of(values: &mut [f32]) -> Self {
        values.sort_by(f32::total_cmp);
        Self {
            avg: values.iter().sum::<f32>() / values.len() as f32,
            p99: percentile(values, 0.99),
            max: values[values.len() - 1],
        }
    }
}

/// The smallest value with at least `fraction` of `sorted` at or below it.
fn percentile(sorted: &[f32], fraction: f32) -> f32 {
    let rank = (fraction * sorted.len() as f32).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Top of the latency graph: twice the median latency, rounded up to a
/// multiple of 5 ms so the scale changes in visible steps.
fn latency_top(median: f32) -> f32 {
    (median * 2.0 / 5.0).ceil().max(1.0) * 5.0
}

/// Figures over the window, refreshed once per second so they stay readable.
pub struct Summary {
    pub latency: Spread,
    pub transfer: Spread,
    pub decode: Spread,
    pub render: Spread,
    pub frame_time: Spread,
    pub latency_top: f32,
}

#[derive(Default)]
pub struct Stats {
    started: Option<Duration>,
    frames: u32,
    /// When the latest frame was presented, on the monotonic clock.
    pub last_present: Option<Duration>,
    /// Frames presented within the window, oldest first.
    pub samples: VecDeque<Sample>,
    pub fps: Option<f64>,
    pub summary: Option<Summary>,
    /// Audio buffer depth in milliseconds and underrun count while audio
    /// plays, refreshed with the summary.
    pub audio: Option<Figures>,
}

impl Stats {
    /// Records a frame presented at `now`, given when it was captured,
    /// dequeued, and ready, all on the monotonic clock.
    fn record(&mut self, now: Duration, [captured, dequeued, ready]: [Duration; 3], audio: &Audio) {
        let ms = |time: Duration| time.as_secs_f32() * 1000.0;
        let parts = [(captured, dequeued), (dequeued, ready), (ready, now)]
            .map(|(start, end)| end.checked_sub(start));
        // The first frame has no frame time, so it adds no sample.
        if let ([Some(transfer), Some(decode), Some(render)], Some(last)) =
            (parts, self.last_present)
        {
            while self
                .samples
                .front()
                .is_some_and(|sample| now.saturating_sub(sample.at) > WINDOW)
            {
                self.samples.pop_front();
            }
            self.samples.push_back(Sample {
                at: now,
                latency: ms(transfer + decode + render),
                transfer: ms(transfer),
                decode: ms(decode),
                render: ms(render),
                frame_time: ms(now.saturating_sub(last)),
            });
        }
        self.last_present = Some(now);
        self.frames += 1;
        let started = *self.started.get_or_insert(now);
        let elapsed = now.saturating_sub(started);
        if elapsed >= Duration::from_secs(1) {
            self.fps = Some(f64::from(self.frames) / elapsed.as_secs_f64());
            self.started = Some(now);
            self.frames = 0;
            self.summary = (!self.samples.is_empty()).then(|| self.summarize());
            self.audio = audio.readings().figures;
        }
    }

    fn summarize(&self) -> Summary {
        let values = |value: fn(&Sample) -> f32| self.samples.iter().map(value).collect::<Vec<_>>();
        let mut latency = values(|sample| sample.latency);
        Summary {
            latency: Spread::of(&mut latency),
            latency_top: latency_top(percentile(&latency, 0.5)),
            transfer: Spread::of(&mut values(|sample| sample.transfer)),
            decode: Spread::of(&mut values(|sample| sample.decode)),
            render: Spread::of(&mut values(|sample| sample.render)),
            frame_time: Spread::of(&mut values(|sample| sample.frame_time)),
        }
    }
}

/// Returns the format to draw in when a surface with `caps` supports the
/// presentation and alpha modes the renderer needs.
fn surface_format(caps: &SurfaceCapabilities) -> Result<TextureFormat, String> {
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|format| {
            matches!(
                format,
                TextureFormat::Bgra8Unorm | TextureFormat::Rgba8Unorm
            )
        })
        .ok_or("Surface does not support Bgra8Unorm or Rgba8Unorm")?;
    if !caps.present_modes.contains(&platform::PRESENT_MODE) {
        let mode = format!("{:?}", platform::PRESENT_MODE).to_lowercase();
        return Err(format!("Surface does not support {mode} presentation"));
    }
    // Auto resolves to one of these, and wgpu panics if neither exists.
    if !caps.alpha_modes.iter().any(|mode| {
        matches!(
            mode,
            CompositeAlphaMode::Opaque | CompositeAlphaMode::Inherit
        )
    }) {
        return Err("Surface does not support opaque alpha".into());
    }
    // Corners Softsink rounds need a surface the compositor blends.
    if platform::ROUNDS_CORNERS
        && !caps
            .alpha_modes
            .contains(&CompositeAlphaMode::PreMultiplied)
    {
        return Err("Surface does not support pre-multiplied alpha".into());
    }
    Ok(format)
}

/// Opens a device on `adapter` when its surface supports what the renderer
/// needs, naming the adapter in any error.
async fn open(
    surface: &Surface<'_>,
    adapter: &Adapter,
) -> Result<(Device, Queue, TextureFormat), String> {
    let info = adapter.get_info();
    let named = |message: String| format!("{} ({:?}): {message}", info.name, info.backend);
    let format = surface_format(&surface.get_capabilities(adapter)).map_err(named)?;
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            // The renderer stays within the downlevel limits apart from
            // texture size, as the surface and capture textures can exceed
            // their texture size limit.
            required_limits: Limits::downlevel_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        })
        .await
        .map_err(|request| named(request.to_string()))?;
    Ok((device, queue, format))
}

/// Opens the first adapter that works, trying the preferred adapter's GPU
/// on other backends first and, with `software`, software adapters last.
async fn fallback(
    instance: &Instance,
    surface: &Surface<'_>,
    gpu: Option<(u32, u32)>,
    software: bool,
) -> Option<(Device, Queue, TextureFormat)> {
    let mut adapters = instance.enumerate_adapters(Backends::all()).await;
    adapters.retain(|adapter| software || adapter.get_info().device_type != DeviceType::Cpu);
    adapters.sort_by_key(|adapter| {
        let info = adapter.get_info();
        (
            info.device_type == DeviceType::Cpu,
            Some((info.vendor, info.device)) != gpu,
        )
    });
    for adapter in adapters {
        if let Ok(opened) = open(surface, &adapter).await {
            let info = adapter.get_info();
            eprintln!("Using graphics adapter {} ({:?})", info.name, info.backend);
            return Some(opened);
        }
    }
    None
}

/// wgpu polling and egui staging can panic on device loss. Other panics still
/// reach the caller.
fn with_device<T>(loss: &OnceLock<String>, run: impl FnOnce() -> T) -> Result<T, &str> {
    if let Some(reason) = loss.get() {
        return Err(reason);
    }
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(result) => Ok(result),
        Err(panic) => Err(loss.get().unwrap_or_else(|| resume_unwind(panic))),
    }
}

/// Updates which touch egui treats as the pointer: the first one down, until
/// it lifts or is cancelled.
fn track_touch(pointer: &mut Option<u64>, event: &WindowEvent) {
    if let WindowEvent::Touch(touch) = event {
        match touch.phase {
            TouchPhase::Started => {
                pointer.get_or_insert(touch.id);
            }
            TouchPhase::Ended | TouchPhase::Cancelled if *pointer == Some(touch.id) => {
                *pointer = None;
            }
            _ => {}
        }
    }
}

fn create_surface(
    instance: &Instance,
    window: Arc<Window>,
) -> Result<Surface<'static>, Box<dyn Error>> {
    // The Vulkan backend panics if the compositor rejects a Wayland surface.
    catch_unwind(AssertUnwindSafe(|| instance.create_surface(window)))
        .map_err(|_| "Graphics backend could not create the window surface")?
        .map_err(Into::into)
}

impl Renderer {
    pub async fn new(
        window: Arc<Window>,
        proxy: EventLoopProxy<Event>,
    ) -> Result<Self, Box<dyn Error>> {
        let descriptor = InstanceDescriptor::new_without_display_handle();
        // FXC ships in the system directory, which Windows searches before
        // the working directory and the PATH, where a stray DXC could
        // otherwise break DirectX 12.
        #[cfg(target_os = "windows")]
        let descriptor = {
            let mut descriptor = descriptor;
            descriptor.backend_options.dx12.shader_compiler = Dx12Compiler::Fxc;
            descriptor
        };
        let instance = Instance::new(descriptor);
        let surface = create_surface(&instance, window.clone())?;
        let preferred = instance
            .request_adapter(&RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await;
        let gpu = preferred.as_ref().ok().map(|adapter| {
            let info = adapter.get_info();
            (info.vendor, info.device)
        });
        let software = preferred
            .as_ref()
            .is_ok_and(|adapter| adapter.get_info().device_type == DeviceType::Cpu);
        let opened = match &preferred {
            Ok(adapter) => open(&surface, adapter).await,
            Err(request) => Err(request.to_string()),
        };
        // The preferred adapter can lack what the surface needs, such as a
        // Vulkan driver without mailbox presentation, while another backend
        // for the same GPU has it. A software renderer comes only after every
        // hardware adapter. Failing all, the error stays the preferred
        // adapter's.
        let (device, queue, format) = match opened {
            Ok(opened) if !software => opened,
            Ok(opened) => fallback(&instance, &surface, gpu, false)
                .await
                .unwrap_or(opened),
            Err(error) => fallback(&instance, &surface, gpu, true)
                .await
                .ok_or(error)?,
        };
        let device_loss = Arc::new(OnceLock::new());
        let loss = device_loss.clone();
        device.set_device_lost_callback(move |reason, message| {
            let _ = loss.set(if message.is_empty() {
                format!("{reason:?}")
            } else {
                message
            });
            // A frame event wakes the UI even when capture is idle. The loss
            // belongs to this device, so a late wake cannot replace its successor.
            let _ = proxy.send_event(Event::Frame);
        });
        let loss = device_loss.clone();
        device.on_uncaptured_error(Arc::new(move |error| {
            // Allocation and validation errors can follow the device-lost callback.
            if loss.get().is_none() {
                panic!("wgpu error: {error}");
            }
        }));
        let size = window.inner_size();
        let config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: SurfaceColorSpace::Auto,
            width: size.width,
            height: size.height,
            present_mode: platform::PRESENT_MODE,
            desired_maximum_frame_latency: 1,
            // Opaque where offered, otherwise Inherit, which Android surfaces
            // use to take opacity from the window.
            alpha_mode: CompositeAlphaMode::Auto,
            view_formats: vec![],
        };
        let create_pipeline = |label, source: &str, blend| {
            let shader = device.create_shader_module(ShaderModuleDescriptor {
                label: Some(label),
                source: ShaderSource::Wgsl(source.into()),
            });
            device.create_render_pipeline(&RenderPipelineDescriptor {
                label: Some(label),
                layout: None,
                vertex: VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(FragmentState {
                    module: &shader,
                    entry_point: Some("fragment"),
                    compilation_options: Default::default(),
                    targets: &[Some(ColorTargetState {
                        format,
                        blend,
                        write_mask: ColorWrites::ALL,
                    })],
                }),
                primitive: PrimitiveState::default(),
                depth_stencil: None,
                multisample: MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = create_pipeline("Video", include_str!("video.wgsl"), None);
        // Multiplies the colour and alpha already drawn by the shader's alpha.
        let multiply = BlendComponent {
            src_factor: BlendFactor::Zero,
            dst_factor: BlendFactor::SrcAlpha,
            operation: BlendOperation::Add,
        };
        let corners = create_pipeline(
            "Window corners",
            include_str!("corners.wgsl"),
            Some(BlendState {
                color: multiply,
                alpha: multiply,
            }),
        );
        let sampler = device.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        let uniform = device.create_buffer(&BufferDescriptor {
            label: Some("Video parameters"),
            size: CROP_OFFSET + 16,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let egui = egui_winit::State::new(
            egui::Context::default(),
            egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(device.limits().max_texture_dimension_2d as usize),
        );
        let overlay = with_device(&device_loss, || {
            egui_wgpu::Renderer::new(&device, format, Default::default())
        })
        .map_err(|reason| format!("Graphics device lost during setup: {reason}"))?;
        let mut renderer = Self {
            window,
            instance,
            surface: Some(surface),
            config,
            size,
            device,
            device_loss,
            queue,
            pipeline,
            corners,
            sampler,
            uniform,
            orientation: None,
            video: None,
            egui,
            pointer_touch: None,
            unpainted: false,
            overlay,
            stats: Stats::default(),
            last_frame: None,
            rounded: false,
            presented: false,
        };
        renderer.resize(size)?;
        if let Some(reason) = renderer.device_loss() {
            return Err(format!("Graphics device lost during setup: {reason}").into());
        }
        Ok(renderer)
    }

    pub fn device_loss(&self) -> Option<&str> {
        self.device_loss.get().map(String::as_str)
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) -> Result<(), Box<dyn Error>> {
        self.size = size;
        if size.width != 0 && size.height != 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            let surface = match &self.surface {
                Some(surface) => surface,
                None => self
                    .surface
                    .insert(create_surface(&self.instance, self.window.clone())?),
            };
            let scope = self.device.push_error_scope(ErrorFilter::Validation);
            surface.configure(&self.device, &self.config);
            if let Some(error) = pollster::block_on(scope.pop()) {
                self.surface = None;
                return Err(error.into());
            }
        }
        Ok(())
    }

    pub fn egui_ctx(&self) -> &egui::Context {
        self.egui.egui_ctx()
    }

    /// Passes an event to egui and returns whether egui wants a redraw.
    pub fn window_event(&mut self, event: &WindowEvent) -> bool {
        track_touch(&mut self.pointer_touch, event);
        // A Wayland compositor can send the mouse's leave after the touch that
        // replaces it. egui would forget where the touch is and never see it
        // lift.
        if cfg!(target_os = "linux")
            && self.pointer_touch.is_some()
            && matches!(event, WindowEvent::CursorLeft { .. })
        {
            return false;
        }
        self.egui.on_window_event(&self.window, event).repaint
    }

    pub fn zoom(&self, ui: &mut Ui, steps: f64) {
        if let Some(video) = &self.video
            && let Some(geometry) =
                ui.video_geometry(ui.video_top(&self.window), &self.screen(), video.mode)
        {
            geometry.zoom(&mut ui.view, steps, geometry.center());
        }
    }

    fn screen(&self) -> ScreenDescriptor {
        ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: egui_winit::pixels_per_point(self.egui.egui_ctx(), &self.window),
        }
    }

    fn write_crop(&self, crop: [f32; 4]) {
        let bytes = crop.map(f32::to_le_bytes);
        self.queue
            .write_buffer(&self.uniform, CROP_OFFSET, bytes.as_flattened());
    }

    pub fn live(&self) -> bool {
        self.last_frame.is_some_and(|at| at.elapsed() < LIVE)
    }

    pub fn clear_video(&mut self) {
        self.video = None;
        self.last_frame = None;
    }

    /// Has the interface handle pending input against the frame on screen,
    /// without needing a surface. The next `draw` paints the result.
    pub fn handle_input(&mut self, ui: &mut Ui, audio: &Audio) {
        if self.size.width == 0 || self.size.height == 0 || self.device_loss().is_some() {
            return;
        }
        let input = self.egui.take_egui_input(&self.window);
        let mut output = self.run_ui(input, ui, audio, &self.screen());
        for id in output.textures_delta.free.drain() {
            self.overlay.free_texture(&id);
        }
        self.unpainted = true;
    }

    /// Runs the interface and applies its platform output and texture updates.
    /// The caller frees textures once nothing it paints uses them.
    fn run_ui(
        &mut self,
        input: egui::RawInput,
        ui: &mut Ui,
        audio: &Audio,
        screen: &ScreenDescriptor,
    ) -> egui::FullOutput {
        let mode = self.video.as_ref().map(|video| video.mode);
        let mut output = self.egui.egui_ctx().run_ui(input, |root| {
            ui.show(root, &self.window, mode, &self.stats, audio, screen);
        });
        self.egui
            .handle_platform_output(&self.window, std::mem::take(&mut output.platform_output));
        for (id, deltas) in output.textures_delta.set.drain() {
            for delta in deltas {
                self.overlay
                    .update_texture(&self.device, &self.queue, id, &delta);
            }
        }
        output
    }

    /// Draws the latest frame and the interface, and returns when the
    /// interface needs the next redraw if no frame arrives first.
    pub fn draw(&mut self, inbox: &Mutex<Inbox>, ui: &mut Ui, audio: &Audio) -> Option<Instant> {
        if self.size.width == 0 || self.size.height == 0 || self.device_loss().is_some() {
            return None;
        }
        let mut configure = self.surface.is_none();
        let rounded = ui.rounded_corners(&self.window);
        if self.rounded != rounded {
            self.rounded = rounded;
            // Only corners Softsink rounds need a surface the compositor
            // blends with per-pixel alpha.
            if platform::ROUNDS_CORNERS {
                self.config.alpha_mode = if rounded {
                    CompositeAlphaMode::PreMultiplied
                } else {
                    CompositeAlphaMode::Auto
                };
                configure = true;
            }
            platform::round_corners(&self.window, rounded);
        }
        if configure && self.resize(self.size).is_err() {
            return Some(Instant::now() + SURFACE_RETRY);
        }
        if self.device_loss().is_some() {
            return None;
        }
        let mut next = self.surface.as_ref()?.get_current_texture();
        if matches!(next, CurrentSurfaceTexture::Outdated)
            && self.resize(self.window.inner_size()).is_ok()
            && self.size.width != 0
            && self.size.height != 0
            && self.device_loss().is_none()
        {
            next = self.surface.as_ref()?.get_current_texture();
        }
        let output = match next {
            CurrentSurfaceTexture::Success(output) | CurrentSurfaceTexture::Suboptimal(output) => {
                output
            }
            _ if self.device_loss().is_some() => return None,
            CurrentSurfaceTexture::Outdated | CurrentSurfaceTexture::Timeout => {
                return Some(Instant::now() + SURFACE_RETRY);
            }
            CurrentSurfaceTexture::Lost => {
                self.surface = None;
                self.size = self.window.inner_size();
                return Some(Instant::now() + SURFACE_RETRY);
            }
            _ => {
                let mut inbox = inbox.lock().unwrap();
                if let Some(frame) = inbox.latest.take() {
                    inbox.spare = frame.bytes;
                }
                return None;
            }
        };

        let frame = inbox.lock().unwrap().latest.take();
        let timing = frame.map(|frame| {
            self.upload(&frame);
            let timing = [frame.timestamp, frame.dequeued, frame.ready];
            inbox.lock().unwrap().spare = frame.bytes;
            timing
        });

        let view = output
            .texture
            .create_view(&TextureViewDescriptor::default());
        if self.device_loss().is_some() {
            output.texture.destroy();
            return None;
        }
        let mut encoder = self
            .device
            .create_command_encoder(&CommandEncoderDescriptor::default());
        let screen = self.screen();
        let input = self.egui.take_egui_input(&self.window);
        let mut repaint = None;
        let mut paint = Vec::new();
        let mut free = Vec::new();
        let mut callback_commands = Vec::new();
        let unpainted = std::mem::take(&mut self.unpainted);
        // Pointer events still update the video input while the controls are hidden.
        if ui.visible(&self.window) || !input.events.is_empty() || unpainted {
            let mut output = self.run_ui(input, ui, audio, &screen);
            repaint = output
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .map(|viewport| viewport.repaint_delay);
            free.extend(output.textures_delta.free.drain());
            paint = self
                .egui
                .egui_ctx()
                .tessellate(output.shapes, output.pixels_per_point);
        }
        if !paint.is_empty() {
            let commands = with_device(&self.device_loss, || {
                self.overlay.update_buffers(
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    &paint,
                    &screen,
                )
            });
            let Ok(commands) = commands else {
                output.texture.destroy();
                return None;
            };
            callback_commands = commands;
        }
        let top = ui.video_top(&self.window);
        let area = video_area(top, &screen);
        let top_px = self.config.height - area[1];
        let orientation = ui.orientation();
        if self.orientation != Some(orientation) {
            let uniform = orientation.uv_rows().map(f32::to_le_bytes);
            self.queue
                .write_buffer(&self.uniform, ORIENTATION_OFFSET, uniform.as_flattened());
            self.orientation = Some(orientation);
        }

        {
            let mut pass = encoder
                .begin_render_pass(&RenderPassDescriptor {
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations {
                            load: LoadOp::Clear(wgpu::Color::BLACK),
                            store: StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            if let Some(video) = &self.video
                && let Some(geometry) = ui.video_geometry(top, &screen, video.mode)
            {
                let ([x, y, width, height], crop) = scale::clip(geometry.place(ui.view), area);
                self.write_crop(crop);
                pass.set_viewport(x, y + top_px as f32, width, height, 0.0, 1.0);
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &video.bindings, &[]);
                pass.draw(0..3, 0..1);
            }
            if !paint.is_empty() {
                self.overlay.render(&mut pass, &paint, &screen);
            }
            // The layout can change while the interface is drawn, and a frame
            // that switched to immersive keeps its corners.
            if platform::ROUNDS_CORNERS && rounded && ui.rounded_corners(&self.window) {
                let style = self.egui.egui_ctx().global_style();
                let radius =
                    f32::from(style.visuals.window_corner_radius.nw) * screen.pixels_per_point;
                pass.set_pipeline(&self.corners);
                pass.set_scissor_rect(0, 0, self.config.width, self.config.height);
                for (mirror, x) in [(0, 0.0), (1, self.config.width as f32 - radius)] {
                    pass.set_viewport(x, 0.0, radius, radius, 0.0, 1.0);
                    pass.draw(0..3, mirror..mirror + 1);
                }
            }
        }
        self.queue
            .submit(callback_commands.into_iter().chain([encoder.finish()]));
        let now = monotonic_now();
        self.queue.present(output);
        if self.device_loss().is_some() {
            // A lost device can leave the acquired texture holding the Vulkan
            // semaphore that wgpu releases when the surface is dropped.
            view.texture().destroy();
            return None;
        }
        #[cfg(target_os = "android")]
        if !self.presented {
            platform::show_window();
        }
        self.presented = true;
        if let Some(timing) = timing {
            self.stats.record(now, timing, audio);
            self.last_frame = Some(Instant::now());
        }
        for id in free {
            self.overlay.free_texture(&id);
        }
        let floor = if self.live() { LIVE } else { ANIMATION_FRAME };
        let next = repaint.and_then(|delay| Instant::now().checked_add(delay.max(floor)));
        // The readout replaces its figures with placeholders once frames
        // stop, which needs one redraw when they go stale.
        let stale = self
            .last_frame
            .filter(|at| ui.settings.stats_visible && at.elapsed() < STALE)
            .map(|at| at + STALE);
        next.into_iter().chain(stale).min()
    }

    /// Renders the current frame at its oriented capture size and copies it
    /// into a mappable buffer, or returns `None` while there is no frame.
    pub fn snapshot(&self) -> Option<Snapshot> {
        if self.device_loss().is_some() {
            return None;
        }
        let video = self.video.as_ref()?;
        let [width, height] = self
            .orientation?
            .size([video.mode.width, video.mode.height]);
        let size = Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&TextureDescriptor {
            label: Some("Snapshot"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: self.config.format,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let stride = (size.width * 4).next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&BufferDescriptor {
            label: Some("Snapshot"),
            size: u64::from(stride) * u64::from(size.height),
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        self.write_crop(FULL_CROP);
        let mut encoder = self
            .device
            .create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let view = texture.create_view(&TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(wgpu::Color::BLACK),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &video.bindings, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            size,
        );
        self.queue.submit([encoder.finish()]);
        Some(Snapshot {
            device: self.device.clone(),
            device_loss: self.device_loss.clone(),
            buffer,
            width: size.width,
            height: size.height,
            stride,
            bgra: self.config.format == TextureFormat::Bgra8Unorm,
        })
    }

    fn upload(&mut self, frame: &Frame) {
        let layout_changed = self
            .video
            .as_ref()
            .is_none_or(|video| video.layout != frame.layout);
        if layout_changed {
            if self.video.is_none() {
                self.stats = Stats::default();
            }
            let textures = frame.layout.planes.map(|plane| {
                plane.map(|plane| {
                    self.device.create_texture(&TextureDescriptor {
                        label: Some("Video plane"),
                        size: Extent3d {
                            width: plane.width,
                            height: plane.height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: TextureDimension::D2,
                        format: match plane.channels {
                            1 => TextureFormat::R8Unorm,
                            2 => TextureFormat::Rg8Unorm,
                            4 => TextureFormat::Rgba8Unorm,
                            _ => unreachable!(),
                        },
                        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                        view_formats: &[],
                    })
                })
            });
            // The shader skips unused planes. Bind the luma view to their slots.
            let views = textures.each_ref().map(|texture| {
                texture
                    .as_ref()
                    .or(textures[0].as_ref())
                    .unwrap()
                    .create_view(&TextureViewDescriptor::default())
            });
            let bindings = self.device.create_bind_group(&BindGroupDescriptor {
                label: Some("Video planes"),
                layout: &self.pipeline.get_bind_group_layout(0),
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::TextureView(&views[0]),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::TextureView(&views[1]),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::TextureView(&views[2]),
                    },
                    BindGroupEntry {
                        binding: 3,
                        resource: BindingResource::Sampler(&self.sampler),
                    },
                    BindGroupEntry {
                        binding: 4,
                        resource: self.uniform.as_entire_binding(),
                    },
                ],
            });
            self.video = Some(Video {
                layout: frame.layout,
                textures,
                bindings,
                mode: frame.mode,
                color: frame.color,
            });
        }
        let video = self.video.as_mut().unwrap();
        if layout_changed || video.color != frame.color || video.mode != frame.mode {
            let (y_offset, y_scale, chroma_scale) = if frame.color.full_range {
                (0.0f32, 1.0f32, 1.0f32)
            } else {
                (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0)
            };
            let kind = match frame.layout.kind {
                LayoutKind::Planar => 0,
                LayoutKind::Nv12 => 1,
                LayoutKind::Yuyv => 2,
            };
            let words = [
                frame.color.kr.to_bits(),
                frame.color.kb.to_bits(),
                y_offset.to_bits(),
                y_scale.to_bits(),
                chroma_scale.to_bits(),
                kind,
                frame.mode.width,
                frame.mode.height,
            ];
            let uniform = words.map(u32::to_le_bytes);
            self.queue
                .write_buffer(&self.uniform, 0, uniform.as_flattened());
            video.mode = frame.mode;
            video.color = frame.color;
        }
        for (plane, texture) in frame
            .layout
            .planes
            .into_iter()
            .flatten()
            .zip(video.textures.iter().flatten())
        {
            self.queue.write_texture(
                texture.as_image_copy(),
                &frame.bytes[plane.offset..],
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(plane.stride),
                    rows_per_image: None,
                },
                texture.size(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{latency_top, percentile, surface_format, track_touch};
    use crate::platform;
    use wgpu::{CompositeAlphaMode, SurfaceCapabilities, TextureFormat};
    use winit::event::{DeviceId, Touch, TouchPhase, WindowEvent};

    fn touch(id: u64, phase: TouchPhase) -> WindowEvent {
        WindowEvent::Touch(Touch {
            device_id: DeviceId::dummy(),
            phase,
            location: (100.0, 100.0).into(),
            force: None,
            id,
        })
    }

    #[test]
    fn the_first_touch_is_the_pointer_until_it_ends() {
        use TouchPhase::{Cancelled, Ended, Moved, Started};
        let mut pointer = None;
        for (id, phase, expected) in [
            (1, Started, Some(1)),
            (2, Started, Some(1)),
            (1, Moved, Some(1)),
            (2, Ended, Some(1)),
            (1, Ended, None),
            (3, Started, Some(3)),
            (3, Cancelled, None),
        ] {
            track_touch(&mut pointer, &touch(id, phase));
            assert_eq!(pointer, expected, "{id} {phase:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a Wayland display and a Vulkan adapter with mailbox presentation"]
    fn device_loss_redraws_the_same_window_while_capture_is_idle() {
        use crate::{App, Blocked, LoadError, Startup};
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        use winit::event_loop::EventLoop;
        use winit::platform::pump_events::EventLoopExtPumpEvents;
        use winit::platform::wayland::EventLoopBuilderExtWayland;

        let mut events = EventLoop::with_user_event()
            .with_wayland()
            .with_any_thread(true)
            .build()
            .unwrap();
        let blocked = Blocked::new(LoadError {
            path: "config.toml".into(),
            detail: "invalid settings".into(),
        })
        .unwrap();
        let mut app = App {
            startup: Startup::Blocked(Box::new(blocked)),
            proxy: events.create_proxy(),
            modifiers: Default::default(),
            renderer: None,
            redraw_at: None,
            error: None,
        };
        let mut presented = |app: &mut App| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                events.pump_app_events(Some(Duration::from_millis(100)), app);
                assert!(app.error.is_none(), "{:?}", app.error);
                if let Some(renderer) = &app.renderer
                    && renderer.presented
                    && renderer.device_loss().is_none()
                {
                    break;
                }
                assert!(Instant::now() < deadline, "timed out waiting for a frame");
            }
        };
        presented(&mut app);
        let old = app.renderer.as_ref().unwrap();
        let window = old.window.clone();
        let lost = old.device_loss.clone();
        old.device.destroy();
        old.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        assert!(lost.get().is_some());
        presented(&mut app);
        assert!(Arc::ptr_eq(&window, &app.renderer.as_ref().unwrap().window));
        assert!(app.startup.view().0.settings_error.is_some());

        // A tap that replaces the mouse clicks without a surface to draw on.
        let device_id = DeviceId::dummy();
        let renderer = app.renderer.as_mut().unwrap();
        let surface = renderer.surface.take();
        renderer.window_event(&WindowEvent::CursorMoved {
            device_id,
            position: (50.0, 50.0).into(),
        });
        renderer.window_event(&touch(0, TouchPhase::Started));
        renderer.window_event(&WindowEvent::CursorLeft { device_id });
        renderer.window_event(&touch(0, TouchPhase::Ended));
        let (ui, audio, _) = app.startup.view();
        renderer.handle_input(ui, audio);
        let clicked = |input: &egui::InputState| input.pointer.any_click();
        assert!(renderer.egui_ctx().input(clicked));
        assert!(renderer.unpainted);
        renderer.surface = surface;

        // A clipboard snapshot can retain the device past suspension.
        let retired = app.renderer.take().unwrap().device.clone();
        let resumed = app.open_renderer(window).unwrap();
        let active = resumed.device_loss.clone();
        app.renderer = Some(resumed);
        retired.destroy();
        retired.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        presented(&mut app);
        assert!(Arc::ptr_eq(&active, &app.renderer.unwrap().device_loss));
    }

    #[test]
    fn an_adapter_qualifies_only_with_the_platform_present_mode() {
        let mut caps = SurfaceCapabilities {
            formats: vec![TextureFormat::Bgra8Unorm],
            present_modes: vec![platform::PRESENT_MODE],
            alpha_modes: vec![
                CompositeAlphaMode::Opaque,
                CompositeAlphaMode::PreMultiplied,
            ],
            ..Default::default()
        };
        assert_eq!(surface_format(&caps), Ok(TextureFormat::Bgra8Unorm));
        caps.present_modes = vec![wgpu::PresentMode::Fifo];
        assert!(surface_format(&caps).is_err());
    }

    #[test]
    fn percentile_takes_the_nearest_rank() {
        let sorted: Vec<f32> = (1..=200).map(|value| value as f32).collect();
        assert_eq!(percentile(&sorted, 0.99), 198.0);
        assert_eq!(percentile(&sorted[..1], 0.99), 1.0);
    }

    #[test]
    fn latency_top_doubles_the_median_up_to_a_multiple_of_five() {
        assert_eq!(latency_top(11.6), 25.0);
        assert_eq!(latency_top(10.0), 20.0);
        assert_eq!(latency_top(0.0), 5.0);
    }
}
