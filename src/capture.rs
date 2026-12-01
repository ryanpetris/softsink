use std::collections::BTreeMap;
use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use winit::event_loop::EventLoopProxy;

use crate::decode::{Color, Layout, PixelFormat, decode_jpeg};
use crate::platform::{capture as platform_capture, monotonic_now};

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
}

impl Status {
    fn publish(&self, proxy: &EventLoopProxy<Event>) -> bool {
        proxy.send_event(Event::Status(self.clone())).is_ok()
    }
}

pub enum Event {
    #[cfg(target_os = "android")]
    Lifecycle(i32),
    Frame,
    Status(Status),
    ModeFailed(String, Mode),
    Encoded(Vec<u8>),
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

/// The saved mode while the device still lists it, or else the automatic
/// choice among the listed modes other than `failed`, a picked mode that
/// could not start.
fn requested_mode(listed: &[Mode], saved: Option<Mode>, failed: Option<Mode>) -> Option<Mode> {
    saved
        .filter(|mode| mode.valid_interval() && listed.contains(mode))
        .or_else(|| choose_mode(listed.iter().copied().filter(|&mode| Some(mode) != failed)))
}

/// One attempt to stream a source: the picked mode it leaves out of the
/// automatic choice, and the picked mode it requested, if any.
struct Attempt {
    failed: Option<Mode>,
    manual: Option<Mode>,
}

enum Next {
    Device(Source),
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
    mut picked: BTreeMap<String, Mode>,
) {
    #[cfg(target_os = "android")]
    if !await_resume(&commands) {
        return;
    }
    let mut status = Status {
        devices: platform_capture::devices(),
        ..Default::default()
    };
    let mut preferred = status
        .devices
        .iter()
        .find(|source| Some(source.name.as_str()) == last_source.as_deref())
        .cloned();
    let mut failed = Vec::new();
    // A picked mode that failed to start, kept out of the automatic choice
    // for its source until the user chooses again or the source fails
    // outright, so a fallback that later restarts does not land on it.
    let mut failed_mode: Option<(Source, Mode)> = None;
    let mut idle = None;
    loop {
        if let Some(source) = candidates(&status.devices, preferred.as_ref(), &failed)
            .into_iter()
            .next()
        {
            let mut attempt = Attempt {
                failed: failed_mode
                    .as_ref()
                    .filter(|(failed, _)| *failed == source)
                    .map(|&(_, mode)| mode),
                manual: None,
            };
            let result = stream(
                &source,
                &mut status,
                &mut picked,
                &inbox,
                &proxy,
                &commands,
                &mut attempt,
            );
            if status.device.take().is_some() {
                idle = None;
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
                Ok(Next::Exit) => return,
                #[cfg(target_os = "android")]
                Ok(Next::Suspend) => {
                    if !await_resume(&commands) {
                        return;
                    }
                    preferred = Some(source);
                    status.devices = platform_capture::devices();
                    failed.clear();
                }
                Err(error) => {
                    eprintln!("Capture failed for {}: {error}", source.name);
                    status.devices = platform_capture::devices();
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
                    if let Some(mode) = attempt.manual
                        && picked.get(&source.name) == Some(&mode)
                        && status.devices.contains(&source)
                    {
                        picked.remove(&source.name);
                        if proxy
                            .send_event(Event::ModeFailed(source.name.clone(), mode))
                            .is_err()
                        {
                            return;
                        }
                        if requested_mode(&status.modes, None, Some(mode)).is_some() {
                            failed_mode = Some((source.clone(), mode));
                            preferred = Some(source);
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
            if !status.publish(&proxy) {
                return;
            }
            idle = Some(status.clone());
        }
        failed.clear();
        match commands.recv_timeout(Duration::from_secs(1)) {
            #[cfg(target_os = "android")]
            Ok(Command::Active(active)) => {
                if !active && !await_resume(&commands) {
                    return;
                }
                status.devices = platform_capture::devices();
            }
            Ok(Command::Sources(sources)) => status.devices = sources,
            Ok(Command::Device(source)) => preferred = Some(source),
            Ok(Command::Mode(source, mode)) => {
                picked.insert(source.name, mode);
            }
            Err(RecvTimeoutError::Timeout) => status.devices = platform_capture::devices(),
            Err(RecvTimeoutError::Disconnected) => return,
        };
    }
}

fn stream(
    source: &Source,
    status: &mut Status,
    picked: &mut BTreeMap<String, Mode>,
    inbox: &Mutex<Inbox>,
    proxy: &EventLoopProxy<Event>,
    commands: &Receiver<Command>,
    attempt: &mut Attempt,
) -> io::Result<Next> {
    #[cfg(target_os = "android")]
    if !crate::platform::foreground() {
        return Ok(Next::Suspend);
    }
    let device = platform_capture::open(source)?;
    status.modes = device.modes()?;
    let saved = picked.get(&source.name).copied();
    let requested = requested_mode(&status.modes, saved, attempt.failed)
        .ok_or_else(|| io::Error::other("Device has no usable modes"))?;
    attempt.manual = saved.filter(|&saved| saved == requested);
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
        if !status.publish(proxy) {
            return Ok(Next::Exit);
        }
        let mut jpeg = Vec::new();
        let mut bytes = Vec::new();
        loop {
            match commands.try_recv() {
                #[cfg(target_os = "android")]
                Ok(Command::Active(false)) => return Ok(Next::Suspend),
                Ok(Command::Device(next))
                    if status.device.as_ref() != Some(&next) && status.devices.contains(&next) =>
                {
                    return Ok(Next::Device(next));
                }
                Ok(Command::Mode(source, mode)) => {
                    let selected = status.device.as_ref() == Some(&source);
                    picked.insert(source.name.clone(), mode);
                    if selected && status.mode != Some(mode) {
                        return Ok(Next::Device(source));
                    }
                }
                Ok(Command::Sources(sources)) if sources != status.devices => {
                    status.devices = sources;
                    if !status.publish(proxy) {
                        return Ok(Next::Exit);
                    }
                }
                Err(TryRecvError::Disconnected) => return Ok(Next::Exit),
                _ => {}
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
                Some(decoder) => decode_jpeg(decoder, &jpeg, &mut bytes, mode.width, mode.height),
                None => raw_layout,
            };
            let Some(layout) = layout else { continue };
            let frame = Frame {
                mode,
                layout,
                color,
                bytes,
                timestamp,
                dequeued,
                ready: monotonic_now(),
            };
            if status.mode.is_none() {
                status.mode = Some(mode);
                if !status.publish(proxy) {
                    return Ok(Next::Exit);
                }
            }
            let previous = inbox.lock().unwrap().latest.replace(frame);
            let wake = previous.is_none();
            bytes = previous.map_or_else(Vec::new, |frame| frame.bytes);
            if wake && proxy.send_event(Event::Frame).is_err() {
                return Ok(Next::Exit);
            }
        }
    })();
    let stop = stream.stop();
    #[cfg(target_os = "android")]
    if matches!(result, Ok(Next::Suspend)) {
        return result;
    }
    result.and_then(|command| stop.map(|()| command))
}

#[cfg(test)]
mod tests {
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
        let source = |name: &str| Source {
            id: name.to_owned(),
            name: name.to_owned(),
        };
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
            requested_mode(&[automatic, manual], Some(manual), None),
            Some(manual)
        );
        assert_eq!(
            requested_mode(&[automatic], Some(manual), None),
            Some(automatic)
        );
    }

    #[test]
    fn a_failed_pick_is_left_out_of_the_automatic_choice() {
        let hd = mode(PixelFormat::Nv12, 1920, 1080, 1, 30);
        let fast = mode(PixelFormat::Nv12, 1280, 720, 1, 60);
        assert_eq!(requested_mode(&[hd, fast], None, None), Some(hd));
        assert_eq!(requested_mode(&[hd, fast], None, Some(hd)), Some(fast));
        assert_eq!(requested_mode(&[hd], None, Some(hd)), None);
    }
}
