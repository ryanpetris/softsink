use std::collections::BTreeMap;
use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use winit::event_loop::EventLoopProxy;

use crate::decode::{Color, Layout, PixelFormat, decode_jpeg};
use crate::platform::{capture as platform_capture, monotonic_now};

const DECODE_OUTAGE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mode {
    pub pixel: PixelFormat,
    pub width: u32,
    pub height: u32,
    pub interval: ModeInterval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeInterval {
    pub numerator: u32,
    pub denominator: u32,
}

impl Mode {
    pub fn fps(self) -> f64 {
        f64::from(self.interval.denominator) / f64::from(self.interval.numerator)
    }

    fn valid_interval(self) -> bool {
        self.interval.numerator != 0 && self.interval.denominator != 0
    }
}

pub struct Frame {
    pub mode: Mode,
    pub layout: Layout,
    pub color: Color,
    pub bytes: Vec<u8>,
    /// When the device captured the frame, on the monotonic clock.
    pub timestamp: Duration,
    /// When the capture thread dequeued the buffer.
    pub dequeued: Duration,
    /// When the frame was copied out, decoded, and ready for the renderer.
    pub ready: Duration,
}

pub struct Captured {
    pub timestamp: Duration,
    pub dequeued: Duration,
}

#[derive(Default)]
pub struct Inbox {
    pub latest: Option<Frame>,
    pub spare: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Source {
    pub id: String,
    pub name: String,
}

/// The capture devices and the modes of the current device, if any.
#[derive(Clone, Default, PartialEq)]
pub struct Status {
    pub devices: Vec<Source>,
    pub device: Option<Source>,
    pub modes: Vec<Mode>,
    pub mode: Option<Mode>,
    pub diagnostic: Option<Diagnostic>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Diagnostic {
    #[cfg(target_os = "macos")]
    CameraAccessOff,
    CannotDecodeVideo,
}

impl Diagnostic {
    pub fn message(self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::CameraAccessOff => "Camera Access Is Off",
            Self::CannotDecodeVideo => "Cannot Decode Video",
        }
    }
}

impl Status {
    fn publish(&self, send: &dyn Fn(Event) -> bool) -> bool {
        send(Event::Status(self.clone()))
    }

    fn update_devices(&mut self, devices: Vec<Source>) {
        self.devices = devices;
        #[cfg(target_os = "macos")]
        if platform_capture::camera_access_denied() {
            self.camera_access_off();
        } else if self.diagnostic == Some(Diagnostic::CameraAccessOff) {
            self.diagnostic = None;
        }
    }

    #[cfg(target_os = "macos")]
    fn camera_access_off(&mut self) {
        self.devices.clear();
        if self.diagnostic != Some(Diagnostic::CameraAccessOff) {
            eprintln!(
                "Camera access is off. Allow camera access in System Settings > Privacy & Security > Camera."
            );
            self.diagnostic = Some(Diagnostic::CameraAccessOff);
        }
    }

    fn decode_failed(
        &mut self,
        first_error: &mut Option<(Duration, io::Error)>,
        now: Duration,
        error: io::Error,
    ) -> bool {
        if self.diagnostic == Some(Diagnostic::CannotDecodeVideo) {
            return false;
        }
        let (since, error) = first_error.get_or_insert((now, error));
        if now.saturating_sub(*since) < DECODE_OUTAGE {
            return false;
        }
        eprintln!("Cannot decode MJPEG video: {error}");
        self.diagnostic = Some(Diagnostic::CannotDecodeVideo);
        true
    }
}

pub enum Event {
    #[cfg(target_os = "android")]
    Lifecycle(i32),
    Frame,
    Status(Status),
    ModeFailed(String, Mode),
    #[cfg(target_os = "linux")]
    Encoded(crate::platform::clipboard::Encoded),
    #[cfg(any(target_os = "macos", target_os = "android"))]
    Encoded(Vec<u8>),
    #[cfg(target_os = "windows")]
    ClipboardCopied,
}

pub enum Command {
    #[cfg(target_os = "android")]
    Active(bool),
    Device(Source),
    Mode(Source, Mode),
    Sources(Vec<Source>),
}

pub fn scan_on_request(requests: Receiver<()>, commands: Sender<Command>) {
    while requests.recv().is_ok() {
        if commands
            .send(Command::Sources(platform_capture::devices()))
            .is_err()
        {
            break;
        }
    }
}

/// Picks the fastest mode, then the largest, then an uncompressed one. Modes
/// at least 1920 pixels wide at 16:9 come first, then at 16:10, so a card
/// whose fastest modes are small or 4:3 still opens at a usual widescreen size.
fn choose_mode(modes: impl IntoIterator<Item = Mode>) -> Option<Mode> {
    let modes: Vec<_> = modes
        .into_iter()
        .filter(|mode| mode.valid_interval())
        .collect();
    let widescreen = |mode: &Mode, [width, height]: [u64; 2]| {
        mode.width >= 1920 && u64::from(mode.width) * height == u64::from(mode.height) * width
    };
    [Some([16, 9]), Some([16, 10]), None]
        .into_iter()
        .find_map(|ratio| {
            fastest(
                modes
                    .iter()
                    .copied()
                    .filter(|mode| ratio.is_none_or(|ratio| widescreen(mode, ratio))),
            )
        })
}

fn fastest(modes: impl Iterator<Item = Mode>) -> Option<Mode> {
    modes.max_by(|a, b| {
        let rate_a = u64::from(a.interval.denominator) * u64::from(b.interval.numerator);
        let rate_b = u64::from(b.interval.denominator) * u64::from(a.interval.numerator);
        let area = |mode: &Mode| u64::from(mode.width) * u64::from(mode.height);
        rate_a
            .cmp(&rate_b)
            .then_with(|| area(a).cmp(&area(b)))
            .then_with(|| (a.pixel != PixelFormat::Mjpeg).cmp(&(b.pixel != PixelFormat::Mjpeg)))
    })
}

fn candidates(devices: &[Source], preferred: Option<&Source>, failed: &[Source]) -> Vec<Source> {
    let mut candidates = devices.to_vec();
    candidates.retain(|source| !failed.contains(source));
    candidates.sort_by_key(|source| Some(source) != preferred);
    candidates
}

#[derive(Default)]
struct ModeAttempts {
    failed_pick: Option<Mode>,
    remaining: Option<Vec<Mode>>,
    requested: Option<Mode>,
    manual: bool,
}

impl ModeAttempts {
    fn select(&mut self, listed: &[Mode], saved: Option<Mode>) -> Option<Mode> {
        // Bound retries to the modes on the first open, even if the list changes.
        let remaining = self.remaining.get_or_insert_with(|| {
            listed
                .iter()
                .copied()
                .filter(|mode| mode.valid_interval() && Some(*mode) != self.failed_pick)
                .collect()
        });
        let saved = saved.filter(|mode| mode.valid_interval() && listed.contains(mode));
        self.requested = saved.or_else(|| {
            loop {
                let mode = choose_mode(remaining.iter().copied())?;
                if listed.contains(&mode) {
                    return Some(mode);
                }
                remaining.retain(|candidate| *candidate != mode);
            }
        });
        self.manual = saved.is_some();
        remaining.retain(|mode| Some(*mode) != self.requested);
        self.requested
    }

    fn can_retry(&self) -> bool {
        self.requested.is_some()
            && self
                .remaining
                .as_ref()
                .is_some_and(|modes| !modes.is_empty())
    }
}

enum Next {
    Device(Source),
    #[cfg(target_os = "macos")]
    CameraAccessOff,
    #[cfg(target_os = "android")]
    Suspend,
    Exit,
}

#[cfg(target_os = "android")]
fn await_resume(commands: &Receiver<Command>) -> bool {
    commands
        .iter()
        .any(|command| matches!(command, Command::Active(true)))
}

pub fn run(
    inbox: Arc<Mutex<Inbox>>,
    proxy: EventLoopProxy<Event>,
    commands: Receiver<Command>,
    last_source: Option<String>,
    picked: BTreeMap<String, Mode>,
) {
    let send = |event| proxy.send_event(event).is_ok();
    capture(
        &inbox,
        &commands,
        last_source.as_deref(),
        picked,
        platform_capture::devices,
        &send,
        |source, status, picked, attempt| {
            stream(source, status, picked, &inbox, &send, &commands, attempt)
        },
    );
}

fn capture(
    inbox: &Mutex<Inbox>,
    commands: &Receiver<Command>,
    last_source: Option<&str>,
    mut picked: BTreeMap<String, Mode>,
    scan: impl Fn() -> Vec<Source>,
    send: &dyn Fn(Event) -> bool,
    mut stream: impl FnMut(
        &Source,
        &mut Status,
        &mut BTreeMap<String, Mode>,
        &mut ModeAttempts,
    ) -> io::Result<Next>,
) {
    #[cfg(target_os = "android")]
    if !await_resume(commands) {
        return;
    }
    let devices = scan();
    let mut preferred = devices
        .iter()
        .find(|source| Some(source.name.as_str()) == last_source)
        .cloned();
    let mut status = Status::default();
    status.update_devices(devices);
    let mut failed = Vec::new();
    // A picked mode that failed to start, kept out of the automatic choice
    // for its source until the user chooses again or the source fails
    // outright, so a fallback that later restarts does not land on it.
    let mut failed_mode: Option<(Source, Mode)> = None;
    let mut retry = None;
    let mut idle = None;
    loop {
        let next = retry.take().or_else(|| {
            let source = candidates(&status.devices, preferred.as_ref(), &failed)
                .into_iter()
                .next()?;
            let attempts = ModeAttempts {
                failed_pick: failed_mode
                    .as_ref()
                    .filter(|(failed, _)| *failed == source)
                    .map(|&(_, mode)| mode),
                ..Default::default()
            };
            Some((source, attempts))
        });
        if let Some((source, mut attempts)) = next {
            attempts.requested = None;
            let result = if let Some(next) =
                poll_commands(commands, &source, &mut status, &mut picked, send)
            {
                Ok(next)
            } else if !status.devices.contains(&source) {
                failed_mode.take_if(|(failed, _)| *failed == source);
                continue;
            } else {
                stream(&source, &mut status, &mut picked, &mut attempts)
            };
            if status.device.take().is_some() {
                idle = None;
            }
            if status.diagnostic == Some(Diagnostic::CannotDecodeVideo) {
                status.diagnostic = None;
            }
            let was_running = status.mode.take().is_some();
            if was_running {
                let mut inbox = inbox.lock().unwrap();
                if let Some(frame) = inbox.latest.take() {
                    inbox.spare = frame.bytes;
                }
            }
            match result {
                Ok(Next::Device(source)) => {
                    preferred = Some(source);
                    failed.clear();
                    failed_mode = None;
                }
                #[cfg(target_os = "macos")]
                Ok(Next::CameraAccessOff) => preferred = Some(source),
                Ok(Next::Exit) => return,
                #[cfg(target_os = "android")]
                Ok(Next::Suspend) => {
                    if !await_resume(commands) {
                        return;
                    }
                    preferred = Some(source);
                    status.update_devices(scan());
                    failed.clear();
                }
                Err(error) => {
                    status.update_devices(scan());
                    #[cfg(target_os = "macos")]
                    if status.diagnostic == Some(Diagnostic::CameraAccessOff) {
                        preferred = Some(source);
                        continue;
                    }
                    eprintln!("Capture failed for {}: {error}", source.name);
                    if was_running {
                        // An unplugged source starts over with every mode.
                        if !status.devices.contains(&source) {
                            failed_mode.take_if(|(failed, _)| *failed == source);
                        }
                        failed.clear();
                        preferred = Some(source);
                        continue;
                    }
                    // A source that is no longer listed was unplugged, which
                    // says nothing about its mode.
                    if status.devices.contains(&source)
                        && error.kind() != io::ErrorKind::ResourceBusy
                    {
                        if let Some(mode) = attempts.requested.filter(|_| attempts.manual)
                            && picked.get(&source.name) == Some(&mode)
                        {
                            picked.remove(&source.name);
                            if !send(Event::ModeFailed(source.name.clone(), mode)) {
                                return;
                            }
                            if attempts.can_retry() {
                                failed_mode = Some((source.clone(), mode));
                            }
                        }
                        if attempts.can_retry() {
                            retry = Some((source, attempts));
                            continue;
                        }
                    }
                    failed_mode.take_if(|(failed, _)| *failed == source);
                    preferred = None;
                    failed.push(source);
                }
            }
            continue;
        }
        status.modes.clear();
        if idle.as_ref() != Some(&status) {
            if !status.publish(send) {
                return;
            }
            idle = Some(status.clone());
        }
        failed.clear();
        match commands.recv_timeout(Duration::from_secs(1)) {
            #[cfg(target_os = "android")]
            Ok(Command::Active(active)) => {
                if !active && !await_resume(commands) {
                    return;
                }
                status.update_devices(scan());
            }
            Ok(Command::Sources(sources)) => status.update_devices(sources),
            Ok(Command::Device(source)) => preferred = Some(source),
            Ok(Command::Mode(source, mode)) => {
                picked.insert(source.name, mode);
            }
            Err(RecvTimeoutError::Timeout) => status.update_devices(scan()),
            Err(RecvTimeoutError::Disconnected) => return,
        };
    }
}

fn poll_commands(
    commands: &Receiver<Command>,
    current: &Source,
    status: &mut Status,
    picked: &mut BTreeMap<String, Mode>,
    send: &dyn Fn(Event) -> bool,
) -> Option<Next> {
    loop {
        match commands.try_recv() {
            #[cfg(target_os = "android")]
            Ok(Command::Active(false)) => return Some(Next::Suspend),
            Ok(Command::Device(next))
                if status.device.as_ref() != Some(&next) && status.devices.contains(&next) =>
            {
                return Some(Next::Device(next));
            }
            Ok(Command::Mode(source, mode)) => {
                let selected = *current == source;
                picked.insert(source.name.clone(), mode);
                if selected && status.mode != Some(mode) {
                    return Some(Next::Device(source));
                }
            }
            Ok(Command::Sources(sources)) => {
                let changed = sources != status.devices;
                status.update_devices(sources);
                #[cfg(target_os = "macos")]
                if status.diagnostic == Some(Diagnostic::CameraAccessOff) {
                    return Some(Next::CameraAccessOff);
                }
                if changed && status.device.is_some() && !status.publish(send) {
                    return Some(Next::Exit);
                }
            }
            Err(TryRecvError::Disconnected) => return Some(Next::Exit),
            Err(TryRecvError::Empty) => return None,
            _ => {}
        }
    }
}

fn stream(
    source: &Source,
    status: &mut Status,
    picked: &mut BTreeMap<String, Mode>,
    inbox: &Mutex<Inbox>,
    send: &dyn Fn(Event) -> bool,
    commands: &Receiver<Command>,
    attempts: &mut ModeAttempts,
) -> io::Result<Next> {
    #[cfg(target_os = "android")]
    if !crate::platform::foreground() {
        return Ok(Next::Suspend);
    }
    let device = platform_capture::open(source);
    #[cfg(target_os = "macos")]
    if matches!(&device, Err(error) if error.kind() == io::ErrorKind::PermissionDenied) {
        status.camera_access_off();
        return Ok(Next::CameraAccessOff);
    }
    let device = device?;
    status.modes = device.modes()?;
    let saved = picked.get(&source.name).copied();
    let requested = attempts
        .select(&status.modes, saved)
        .ok_or_else(|| io::Error::other("Device has no usable modes"))?;
    let stream = device.start(requested)?;
    #[cfg(not(target_os = "android"))]
    let mut stream = stream;
    #[cfg(target_os = "android")]
    let Some(mut stream) = stream else {
        return Ok(Next::Suspend);
    };
    let mode = stream.mode;
    let color = stream.color;
    let raw_layout = stream.raw_layout;
    let result = (|| {
        let mut decoder = if mode.pixel == PixelFormat::Mjpeg {
            Some(turbojpeg::Decompressor::new().map_err(io::Error::other)?)
        } else {
            None
        };
        status.device = Some(source.clone());
        if !status.publish(send) {
            return Ok(Next::Exit);
        }
        let mut jpeg = Vec::new();
        let mut bytes = Vec::new();
        let mut first_error = None;
        loop {
            if let Some(next) = poll_commands(commands, source, status, picked, send) {
                return Ok(next);
            }
            let compressed = decoder.is_some();
            let destination = {
                let bytes = &mut bytes;
                let jpeg = &mut jpeg;
                move || {
                    if bytes.capacity() == 0 {
                        *bytes = std::mem::take(&mut inbox.lock().unwrap().spare);
                    }
                    if compressed { jpeg } else { bytes }
                }
            };
            // The timeout keeps commands responsive when the device stops sending frames.
            let Some(Captured {
                timestamp,
                dequeued,
            }) = stream.next(Duration::from_millis(100), destination)?
            else {
                continue;
            };

            let layout = match &mut decoder {
                Some(decoder) => {
                    match decode_jpeg(decoder, &jpeg, &mut bytes, mode.width, mode.height) {
                        Ok(layout) => Some(layout),
                        Err(error) => {
                            if status.decode_failed(&mut first_error, dequeued, error)
                                && !status.publish(send)
                            {
                                return Ok(Next::Exit);
                            }
                            continue;
                        }
                    }
                }
                None => raw_layout,
            };
            let Some(layout) = layout else { continue };
            first_error = None;
            let frame = Frame {
                mode,
                layout,
                color,
                bytes,
                timestamp,
                dequeued,
                ready: monotonic_now(),
            };
            if status.diagnostic.take().is_some() || status.mode.is_none() {
                status.mode = Some(mode);
                if !status.publish(send) {
                    return Ok(Next::Exit);
                }
            }
            let previous = inbox.lock().unwrap().latest.replace(frame);
            let wake = previous.is_none();
            bytes = previous.map_or_else(Vec::new, |frame| frame.bytes);
            if wake && !send(Event::Frame) {
                return Ok(Next::Exit);
            }
        }
    })();
    finish_stream(source, result, stream.stop())
}

fn finish_stream(
    source: &Source,
    result: io::Result<Next>,
    stop: io::Result<()>,
) -> io::Result<Next> {
    if let Err(error) = stop {
        eprintln!("Cannot stop capture for {}: {error}", source.name);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::mpsc;

    use super::*;

    fn mode(pixel: PixelFormat, width: u32, height: u32, num: u32, den: u32) -> Mode {
        Mode {
            pixel,
            width,
            height,
            interval: ModeInterval {
                numerator: num,
                denominator: den,
            },
        }
    }

    fn source(name: &str) -> Source {
        Source {
            id: name.to_owned(),
            name: name.to_owned(),
        }
    }

    fn commands() -> (Sender<Command>, Receiver<Command>) {
        let (sender, receiver) = mpsc::channel();
        #[cfg(target_os = "android")]
        sender.send(Command::Active(true)).unwrap();
        (sender, receiver)
    }

    #[test]
    fn uvc_mjpeg_reports_sustained_decode_failures_and_the_next_valid_frame_decodes() {
        let mut jpeg = turbojpeg::compress(
            turbojpeg::Image {
                pixels: &[128; 16 * 16 * 3][..],
                width: 16,
                height: 16,
                pitch: 16 * 3,
                format: turbojpeg::PixelFormat::RGB,
            },
            90,
            turbojpeg::Subsamp::Sub2x2,
        )
        .unwrap()
        .to_vec();
        let truncated_len = jpeg.len() - 2;
        jpeg.extend_from_slice(&[0, 123, 0xff]);
        let mut frames = crate::uvc::Frames::new(PixelFormat::Mjpeg, jpeg.len());
        let mut decoder = turbojpeg::Decompressor::new().unwrap();
        let mut bytes = Vec::new();
        let mut decode = |payload: &[u8], now| {
            let mut packet = vec![2, 2];
            packet.extend_from_slice(payload);
            frames.packet(&packet, now);
            assert_eq!(frames.ready, payload);
            decode_jpeg(&mut decoder, &frames.ready, &mut bytes, 16, 16)
        };
        assert!(decode(&jpeg, Duration::ZERO).is_ok());

        let mode = mode(PixelFormat::Mjpeg, 16, 16, 1, 30);
        let mut status = Status {
            mode: Some(mode),
            ..Status::default()
        };
        let mut first_error = None;
        let failed_at = Duration::from_secs(1);
        let error = decode(&jpeg[..truncated_len], failed_at).err().unwrap();
        assert!(error.get_ref().unwrap().is::<turbojpeg::Error>());
        let first_message = error.to_string();
        assert!(!status.decode_failed(&mut first_error, failed_at, error));
        for (elapsed, reports) in [
            (DECODE_OUTAGE / 2, false),
            (DECODE_OUTAGE, true),
            (DECODE_OUTAGE * 2, false),
        ] {
            let now = failed_at + elapsed;
            let error = decode(&[1, 2, 3], now).err().unwrap();
            assert_eq!(status.decode_failed(&mut first_error, now, error), reports);
            assert_eq!(
                status.diagnostic,
                (elapsed >= DECODE_OUTAGE).then_some(Diagnostic::CannotDecodeVideo)
            );
        }
        assert_eq!(first_error.as_ref().unwrap().1.to_string(), first_message);
        assert_eq!(status.mode, Some(mode));
        assert!(decode(&jpeg, failed_at + DECODE_OUTAGE * 3).is_ok());
    }

    #[test]
    fn rate_precedes_area_and_format() {
        let fast = mode(PixelFormat::Mjpeg, 1280, 720, 1, 60);
        let slow = mode(PixelFormat::Nv12, 1600, 900, 1001, 60_000);
        assert_eq!(choose_mode([fast, slow]).unwrap().pixel, fast.pixel);
        let fast = mode(PixelFormat::Mjpeg, 1920, 1080, 1, 60);
        let slow = mode(PixelFormat::Nv12, 3840, 2160, 1, 30);
        assert_eq!(choose_mode([fast, slow]), Some(fast));
    }

    #[test]
    fn widescreen_floors_precede_faster_modes() {
        let small = mode(PixelFormat::Yuyv, 1024, 768, 1, 120);
        let tall = mode(PixelFormat::Yuyv, 2048, 1536, 1, 60);
        let wide = mode(PixelFormat::Mjpeg, 1920, 1200, 1, 60);
        let hd = mode(PixelFormat::Mjpeg, 1920, 1080, 1, 30);
        assert_eq!(choose_mode([small, tall, wide, hd]), Some(hd));
        assert_eq!(choose_mode([small, tall, wide]), Some(wide));
        // A 4:3 mode above the floor does not count, so the fastest wins.
        assert_eq!(choose_mode([small, tall]), Some(small));
        // A 16:9 mode narrower than 1920 does not count either.
        let narrow = mode(PixelFormat::Yuyv, 1280, 720, 1, 120);
        assert_eq!(choose_mode([narrow, wide]), Some(wide));
    }

    #[test]
    fn area_precedes_format_at_equal_rate() {
        let small = mode(PixelFormat::Nv12, 1920, 1080, 2, 120);
        let large = mode(PixelFormat::Mjpeg, 3840, 2160, 1, 60);
        assert_eq!(choose_mode([large, small]), Some(large));
    }

    #[test]
    fn uncompressed_wins_at_equal_rate_and_area() {
        let jpeg = mode(PixelFormat::Mjpeg, 1920, 1080, 1, 60);
        let raw = mode(PixelFormat::Yuyv, 1920, 1080, 2, 120);
        assert_eq!(choose_mode([raw, jpeg]).unwrap().pixel, raw.pixel);
    }

    #[test]
    fn discards_invalid_intervals() {
        let invalid = mode(PixelFormat::Nv12, 1920, 1080, 0, 60);
        assert!(choose_mode([invalid]).is_none());
    }

    #[test]
    fn recovery_candidates_follow_scan_order_after_any_retry() {
        let a = source("A");
        let b = source("B");
        let c = source("C");
        let listed = [a.clone(), b.clone(), c.clone()];
        let remaining = [a.clone(), c.clone()];
        assert_eq!(candidates(&listed, Some(&b), &[]), [b.clone(), a, c]);
        assert_eq!(candidates(&remaining, Some(&b), &[]), remaining);
        assert_eq!(candidates(&listed, None, &[b]), remaining);
        assert!(candidates(&listed, None, &listed).is_empty());
        assert!(candidates(&[], None, &[]).is_empty());
        assert_eq!(candidates(&listed, None, &[]), listed);
    }

    #[test]
    fn saved_mode_wins_only_if_still_listed() {
        let automatic = mode(PixelFormat::Nv12, 1920, 1080, 1, 60);
        let manual = mode(PixelFormat::Mjpeg, 1280, 720, 1, 30);
        assert_eq!(
            ModeAttempts::default().select(&[automatic, manual], Some(manual)),
            Some(manual)
        );
        assert_eq!(
            ModeAttempts::default().select(&[automatic], Some(manual)),
            Some(automatic)
        );
    }

    #[test]
    fn automatic_fallback_tries_distinct_modes_on_the_preferred_source() {
        let card = source("Card");
        let other = source("Other");
        let fast = mode(PixelFormat::Nv12, 1920, 1080, 1, 60);
        let slow = mode(PixelFormat::Nv12, 1920, 1080, 1, 30);
        let smaller = mode(PixelFormat::Nv12, 1280, 720, 1, 120);
        let (_sender, receiver) = commands();
        let mut expected = [fast, slow].into_iter();
        capture(
            &Mutex::default(),
            &receiver,
            Some(&card.name),
            BTreeMap::new(),
            || vec![other.clone(), card.clone()],
            &|_| panic!("unexpected capture event"),
            |source, status, _, attempt| {
                assert_eq!(source, &card);
                status.modes = vec![fast, slow, smaller, fast];
                let mode = attempt.select(&status.modes, None).unwrap();
                assert_eq!(mode, expected.next().unwrap());
                if mode == fast {
                    Err(io::Error::other("USB bandwidth unavailable"))
                } else {
                    Ok(Next::Exit)
                }
            },
        );
        assert_eq!(expected.next(), None);
    }

    #[test]
    fn exhausted_source_yields_to_next_source_even_as_its_mode_list_changes() {
        let card = source("Card");
        let other = source("Other");
        let fast = mode(PixelFormat::Nv12, 1920, 1080, 1, 60);
        let slow = mode(PixelFormat::Nv12, 1920, 1080, 1, 30);
        let added = mode(PixelFormat::Nv12, 1920, 1080, 1, 120);
        let (_sender, receiver) = commands();
        let mut expected = [(&card, fast), (&card, slow), (&other, fast)].into_iter();
        capture(
            &Mutex::default(),
            &receiver,
            None,
            BTreeMap::new(),
            || vec![card.clone(), other.clone()],
            &|_| panic!("unexpected capture event"),
            |source, status, _, attempt| {
                let (expected_source, expected_mode) = expected.next().unwrap();
                assert_eq!(source, expected_source);
                status.modes = if expected_mode == slow {
                    vec![fast, slow, added]
                } else {
                    vec![fast, slow, fast]
                };
                assert_eq!(attempt.select(&status.modes, None), Some(expected_mode));
                if source == &card {
                    Err(io::Error::other("mode failed"))
                } else {
                    Ok(Next::Exit)
                }
            },
        );
        assert_eq!(expected.next(), None);
    }

    #[test]
    fn failed_saved_mode_is_forgotten_once_and_skipped_on_recovery() {
        let card = source("Card");
        let manual = mode(PixelFormat::Nv12, 1920, 1080, 1, 50);
        let fast = mode(PixelFormat::Nv12, 1920, 1080, 1, 60);
        let slow = mode(PixelFormat::Nv12, 1920, 1080, 1, 30);
        let (_sender, receiver) = commands();
        let failures = RefCell::new(Vec::new());
        let mut expected = [manual, fast, slow, fast, slow].into_iter();
        capture(
            &Mutex::default(),
            &receiver,
            None,
            BTreeMap::from([(card.name.clone(), manual)]),
            || vec![card.clone()],
            &|event| {
                let Event::ModeFailed(name, mode) = event else {
                    panic!("unexpected capture event");
                };
                failures.borrow_mut().push((name, mode));
                true
            },
            |source, status, picked, attempt| {
                status.modes = vec![manual, fast, slow];
                let saved = picked.get(&source.name).copied();
                let requested = attempt.select(&status.modes, saved).unwrap();
                assert_eq!(requested, expected.next().unwrap());
                assert_eq!(saved, (requested == manual).then_some(manual));
                if expected.as_slice().is_empty() {
                    return Ok(Next::Exit);
                }
                if requested == slow {
                    status.device = Some(source.clone());
                    status.mode = Some(slow);
                }
                Err(io::Error::other("capture failed"))
            },
        );
        assert_eq!(expected.next(), None);
        assert_eq!(failures.into_inner(), [(card.name.clone(), manual)]);
    }

    #[test]
    fn queued_rescan_removes_source_before_its_next_mode() {
        let card = source("Card");
        let other = source("Other");
        let fast = mode(PixelFormat::Nv12, 1920, 1080, 1, 60);
        let slow = mode(PixelFormat::Nv12, 1920, 1080, 1, 30);
        let (sender, receiver) = commands();
        let mut expected = [&card, &other].into_iter();
        capture(
            &Mutex::default(),
            &receiver,
            None,
            BTreeMap::new(),
            || vec![card.clone(), other.clone()],
            &|_| panic!("unexpected capture event"),
            |source, status, _, attempt| {
                assert_eq!(source, expected.next().unwrap());
                status.modes = vec![fast, slow];
                assert_eq!(attempt.select(&status.modes, None), Some(fast));
                if source == &card {
                    sender.send(Command::Sources(vec![other.clone()])).unwrap();
                    Err(io::Error::other("mode failed"))
                } else {
                    assert_eq!(status.devices.as_slice(), std::slice::from_ref(&other));
                    Ok(Next::Exit)
                }
            },
        );
        assert_eq!(expected.next(), None);
    }

    #[test]
    fn selected_source_wins_after_teardown_error() {
        let card = source("Card");
        let other = source("Other");
        let active = mode(PixelFormat::Nv12, 1920, 1080, 1, 60);
        let (sender, receiver) = commands();
        let mut expected = [&card, &other].into_iter();
        let send = |_: Event| panic!("unexpected capture event");
        capture(
            &Mutex::default(),
            &receiver,
            None,
            BTreeMap::new(),
            || vec![card.clone(), other.clone()],
            &send,
            |source, status, picked, _| {
                assert_eq!(source, expected.next().unwrap());
                if source == &card {
                    status.device = Some(card.clone());
                    status.mode = Some(active);
                    sender.send(Command::Device(other.clone())).unwrap();
                    let next = poll_commands(&receiver, source, status, picked, &send).unwrap();
                    finish_stream(source, Ok(next), Err(io::Error::other("stop failed")))
                } else {
                    Ok(Next::Exit)
                }
            },
        );
        assert_eq!(expected.next(), None);
    }
}
