use super::{open_usb, usbfs, with_activity};
use crate::audio::{Balance, CaptureWriter, ControlKind};
use crate::capture::Source;
use crate::uac::{self, CaptureHealth, Clock, Format, RateRange, Version, VolumeRange};
use crate::uvc::QueueSize;
use std::cell::RefCell;
use std::collections::HashMap;
use std::error::Error;
use std::fs::File;
use std::io;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MUTE: u8 = 1;
const VOLUME: u8 = 2;
const FREQUENCY: u8 = 1;

/// The kind of control `InputLevel` provides.
pub const EXTERNAL_CONTROL: ControlKind = ControlKind::Hardware;

type InputResult = Result<(Input, cpal::Host, Option<InputLevel>), Box<dyn Error>>;

pub fn has_sound_card(source: &Source) -> bool {
    with_activity(|env, activity| {
        let id = env.new_string(&source.id)?;
        env.call_method(
            activity,
            jni::jni_str!("hasAudioCapture"),
            jni::jni_sig!("(Ljava/lang/String;)Z"),
            &[(&id).into()],
        )?
        .z()
    })
    .unwrap_or(false)
}

pub fn paired_input<'a>(
    source: &'a Source,
    device: &'a mut Option<Device>,
) -> Option<impl FnOnce() -> InputResult + 'a> {
    (device.is_some() || has_sound_card(source)).then_some(move || {
        let result = match device {
            Some(device) => device.input(),
            None => device.insert(Device::open(source)?).input(),
        };
        if result.as_ref().is_err_and(|error| {
            matches!(error.raw_os_error(), Some(libc::ENODEV | libc::ESHUTDOWN))
        }) {
            *device = None;
        }
        result
            .map(|(input, level)| (input, cpal::default_host(), level))
            .map_err(Into::into)
    })
}

#[derive(Clone, Copy)]
struct Control {
    version: Version,
    index: u16,
    recipient: u8,
    channel: u8,
}

impl Control {
    fn entity(ac: &uac::Control, entity: u8, channel: u8) -> Self {
        Self {
            version: ac.version,
            index: u16::from_be_bytes([entity, ac.interface]),
            recipient: 1,
            channel,
        }
    }

    fn endpoint(endpoint: u8) -> Self {
        Self {
            version: Version::One,
            index: endpoint.into(),
            recipient: 2,
            channel: 0,
        }
    }

    fn read(self, file: &File, request: u8, selector: u8, data: &mut [u8]) -> io::Result<()> {
        let len = usbfs::control(
            file,
            0xa0 | self.recipient,
            request,
            u16::from_be_bytes([selector, self.channel]),
            self.index,
            data,
        )?;
        if len != data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Short USB audio control response",
            ));
        }
        Ok(())
    }

    fn get<const N: usize>(self, file: &File, selector: u8) -> io::Result<[u8; N]> {
        let mut data = [0; N];
        let request = if self.version == Version::One {
            0x81
        } else {
            1
        };
        self.read(file, request, selector, &mut data)?;
        Ok(data)
    }

    fn set(self, file: &File, selector: u8, mut data: impl AsMut<[u8]>) -> io::Result<()> {
        let data = data.as_mut();
        let len = usbfs::control(
            file,
            0x20 | self.recipient,
            1,
            u16::from_be_bytes([selector, self.channel]),
            self.index,
            data,
        )?;
        if len != data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Short USB audio control write",
            ));
        }
        Ok(())
    }

    fn selected_pin(self, file: &File) -> io::Result<u8> {
        let selector = u8::from(self.version == Version::Two);
        self.get(file, selector).map(|[pin]| pin)
    }

    fn frequency(self, file: &File) -> io::Result<u32> {
        match self.version {
            Version::One => self
                .get(file, FREQUENCY)
                .map(|[low, middle, high]| u32::from_le_bytes([low, middle, high, 0])),
            Version::Two => self.get(file, FREQUENCY).map(u32::from_le_bytes),
        }
    }

    fn set_frequency(self, file: &File, rate: u32) -> io::Result<()> {
        let mut bytes = rate.to_le_bytes();
        match self.version {
            Version::One => self.set(file, FREQUENCY, &mut bytes[..3]),
            Version::Two => self.set(file, FREQUENCY, bytes),
        }
    }

    fn ranges<const N: usize>(self, file: &File, selector: u8) -> io::Result<Vec<[u8; N]>> {
        let mut count = [0; 2];
        self.read(file, 2, selector, &mut count)?;
        let size = usize::from(u16::from_le_bytes(count)) * N;
        if size == 0 || size > 4094 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid USB audio control range size",
            ));
        }
        let mut data = vec![0; size + 2];
        self.read(file, 2, selector, &mut data)?;
        if data[..2] != count {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "USB audio control range changed",
            ));
        }
        Ok(data[2..].as_chunks::<N>().0.to_vec())
    }
}

struct ClockRates {
    control: Control,
    writable: bool,
    ratio: (u32, u32),
    ranges: Vec<RateRange>,
}

impl ClockRates {
    fn read(file: &File, ac: &uac::Control, terminal: u8) -> io::Result<Self> {
        let invalid = || unsupported("Invalid USB audio clock");
        let mut id = ac.terminal_clock(terminal).ok_or_else(invalid)?;
        let (mut numerator, mut denominator) = (1u32, 1u32);
        let mut visited = [false; 256];
        loop {
            if std::mem::replace(&mut visited[usize::from(id)], true) {
                return Err(invalid());
            }
            let control = Control::entity(ac, id, 0);
            match ac.clock(id).ok_or_else(invalid)? {
                Clock::Selector(inputs) => {
                    id = uac::selected_source(inputs, || control.selected_pin(file))?;
                }
                Clock::Multiplier(source) => {
                    let num = u16::from_le_bytes(control.get(file, 1)?);
                    let den = u16::from_le_bytes(control.get(file, 2)?);
                    if num == 0 || den == 0 {
                        return Err(invalid());
                    }
                    numerator = numerator.checked_mul(u32::from(num)).ok_or_else(invalid)?;
                    denominator = denominator
                        .checked_mul(u32::from(den))
                        .ok_or_else(invalid)?;
                    id = source;
                }
                Clock::Source { writable } => {
                    let ranges = if writable {
                        control.ranges::<12>(file, FREQUENCY)
                    } else {
                        Ok(Vec::new())
                    };
                    let (ranges, range_error) = match ranges {
                        Ok(ranges) => (ranges, None),
                        Err(error) => (Vec::new(), Some(format_error(error))),
                    };
                    let mut ranges: Vec<_> = ranges
                        .into_iter()
                        .map(|bytes| {
                            let [min, max, step] = bytes.as_chunks::<4>().0 else {
                                unreachable!()
                            };
                            RateRange {
                                min: u32::from_le_bytes(*min),
                                max: u32::from_le_bytes(*max),
                                step: u32::from_le_bytes(*step),
                            }
                        })
                        .filter(|range| range.min != 0 && range.min <= range.max)
                        .collect();
                    if ranges.is_empty() {
                        let rate = control
                            .frequency(file)
                            .and_then(uac::nonzero_rate)
                            .map_err(|error| {
                                range_error
                                    .filter(|error| error.kind() != io::ErrorKind::Unsupported)
                                    .unwrap_or(error)
                            })?;
                        ranges = vec![RateRange::fixed(rate)];
                    }
                    return Ok(Self {
                        control,
                        writable,
                        ratio: (numerator, denominator),
                        ranges,
                    });
                }
            }
        }
    }
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

fn format_error_kind(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::Unsupported
    ) || matches!(error.raw_os_error(), Some(libc::EINVAL | libc::EPIPE))
}

fn format_error(error: io::Error) -> io::Error {
    if format_error_kind(&error) && error.kind() != io::ErrorKind::Unsupported {
        io::Error::new(io::ErrorKind::Unsupported, error)
    } else {
        error
    }
}

pub struct Device {
    file: File,
    held: Option<(u8, Arc<usbfs::Interfaces>)>,
    descriptors: Vec<u8>,
    config: u8,
}

impl Device {
    fn open(source: &Source) -> io::Result<Self> {
        let (file, descriptors, config) = open_usb(source, jni::jni_str!("openAudio"))?;
        Ok(Self {
            file,
            held: None,
            descriptors,
            config,
        })
    }

    fn input(&mut self) -> io::Result<(Input, Option<InputLevel>)> {
        let microframes = usbfs::microframes(&self.file)?;
        let functions = uac::parse(&self.descriptors, self.config, microframes);
        uac::try_functions(
            functions,
            microframes,
            &mut self.held,
            |function, held, incumbent| {
                let interfaces = match held {
                    Some(held) => Arc::clone(held),
                    None => {
                        let interfaces = usbfs::Interfaces::audio(self.file.try_clone()?);
                        interfaces.claim_interface(
                            function.control.interface,
                            Some(&function),
                            incumbent.is_none(),
                        )?;
                        Arc::new(interfaces)
                    }
                };
                let (input, level) = probe_function(&interfaces, function, microframes, incumbent)?;
                Ok((
                    input.format.preference(input.rate),
                    (input, level),
                    interfaces,
                ))
            },
        )
    }
}

fn probe_function(
    interfaces: &Arc<usbfs::Interfaces>,
    mut function: uac::Function,
    microframes: bool,
    incumbent: Option<uac::Preference>,
) -> Result<(Input, Option<InputLevel>), uac::OpenError<Arc<usbfs::Interfaces>>> {
    let mut clocks = HashMap::new();
    let mut candidates = Vec::new();
    let mut failure = None;
    // Clock reads can fail while only the control interface is claimed.
    let mut reusable_claims = true;
    let ac = &function.control;
    let file = &interfaces.file;
    for (index, format) in function.formats.iter().enumerate() {
        let rate = if ac.version == Version::Two {
            let clock = clocks.entry(format.terminal).or_insert_with(|| {
                match ClockRates::read(file, ac, format.terminal) {
                    Ok(clock) => Some(clock),
                    Err(error) => {
                        uac::remember_error(&mut failure, format_error(error));
                        None
                    }
                }
            });
            match clock.as_ref() {
                Some(clock) if !clock.writable => {
                    let rate = clock.ranges[0].min;
                    match format.capture_rate(rate, microframes, clock.ratio, true) {
                        Ok(capture) => Some(uac::Rate {
                            capture,
                            clock: rate,
                        }),
                        Err(error) => {
                            uac::remember_error(&mut failure, error);
                            None
                        }
                    }
                }
                Some(clock) => format.rate(&clock.ranges, microframes, clock.ratio),
                None => None,
            }
        } else {
            format.rate(&format.rates, microframes, (1, 1))
        };
        if let Some(rate) = rate {
            candidates.push((index, rate));
        }
    }
    candidates.sort_by_key(|&(index, rate)| function.formats[index].preference(rate.capture));
    for (index, selected) in candidates {
        let format = &function.formats[index];
        if incumbent.is_some_and(|rank| rank <= format.preference(selected.capture)) {
            break;
        }
        let endpoint = format.endpoint;
        let claim = interfaces.claim_stream(endpoint.interface, &function, incumbent.is_none());
        reusable_claims = claim.is_ok();
        if let Err(error) = claim {
            uac::remember_error(&mut failure, error);
            continue;
        }
        let clock = clocks.get(&format.terminal).and_then(Option::as_ref);
        match configure(file, format, selected, clock, microframes) {
            Ok(rate) if incumbent.is_some_and(|rank| rank <= format.preference(rate)) => {
                let _ = usbfs::alternate(file, endpoint.interface, 0);
            }
            Ok(rate) => {
                let format = function.formats.swap_remove(index);
                let level = InputLevel::open(interfaces, function.control, format.terminal);
                let input = Input {
                    interfaces: Some(Arc::clone(interfaces)),
                    size: format.queue_size(microframes),
                    format,
                    rate,
                    read_only_clock: clock.is_some_and(|clock| !clock.writable),
                };
                return Ok((input, level));
            }
            Err(error) => {
                let _ = usbfs::alternate(&interfaces.file, endpoint.interface, 0);
                uac::remember_error(&mut failure, format_error(error));
            }
        }
    }
    Err(uac::OpenError {
        error: failure.unwrap_or_else(|| unsupported("No supported USB PCM capture format")),
        claims: reusable_claims.then(|| Arc::clone(interfaces)),
    })
}

pub struct Input {
    interfaces: Option<Arc<usbfs::Interfaces>>,
    format: Format,
    pub rate: u32,
    size: QueueSize,
    read_only_clock: bool,
}

impl Input {
    pub fn start(
        mut self,
        mut writer: CaptureWriter,
        failed: impl FnOnce(io::Error) + Send + 'static,
    ) -> io::Result<Stream> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("usb-audio".into())
            .spawn(move || {
                let _ = audio_thread_priority::promote_current_thread_to_real_time(0, self.rate);
                let active = |writer: &CaptureWriter| !stopped.load(Relaxed) && !writer.stopped();
                let interfaces = self.interfaces.take().expect("claimed audio interfaces");
                let endpoint = self.format.endpoint;
                let result =
                    usbfs::Queue::start(interfaces, endpoint, self.size, || active(&writer))
                        .and_then(|mut queue| {
                            let mut frames = Vec::new();
                            let mut health =
                                CaptureHealth::new(self.read_only_clock.then_some(self.rate));
                            let result = loop {
                                if !active(&writer) {
                                    break Ok(());
                                }
                                if let Err(error) =
                                    queue.read(Duration::from_millis(20), |transfer| {
                                        let status = transfer.status();
                                        if matches!(
                                            -status,
                                            libc::ENODEV
                                                | libc::ESHUTDOWN
                                                | libc::ENOENT
                                                | libc::ECONNRESET
                                        ) {
                                            return Err(io::Error::from_raw_os_error(-status));
                                        }
                                        frames.clear();
                                        let mut has_success = false;
                                        let mut has_error = status != 0;
                                        if status == 0 || status == -libc::EXDEV {
                                            for packet in transfer.packets() {
                                                if let Some(packet) = packet {
                                                    has_success = true;
                                                    frames.extend(self.format.pcm(packet));
                                                } else {
                                                    has_error = true;
                                                }
                                            }
                                        }
                                        health.observe(
                                            Instant::now(),
                                            has_success,
                                            has_error,
                                            frames.len(),
                                        )?;
                                        if !frames.is_empty() {
                                            writer.write(
                                                transfer.submitted(),
                                                frames.iter().copied(),
                                            );
                                        }
                                        Ok(())
                                    })
                                {
                                    break Err(error);
                                }
                            };
                            result.and(queue.stop())
                        });
                if active(&writer)
                    && let Err(error) = result
                {
                    failed(error);
                }
            })?;
        Ok(Stream {
            stop,
            thread: Some(thread),
        })
    }
}

fn configure(
    file: &File,
    format: &Format,
    selected: uac::Rate,
    clock: Option<&ClockRates>,
    microframes: bool,
) -> io::Result<u32> {
    let endpoint = format.endpoint;
    // UAC1 frequencies address the active endpoint. UAC2 frequencies address its clock.
    let (control, ranges, ratio) = if let Some(clock) = clock {
        (clock.control, clock.ranges.as_slice(), clock.ratio)
    } else {
        usbfs::alternate(file, endpoint.interface, endpoint.alt)?;
        if !format.endpoint_rate_control {
            return Ok(selected.capture);
        }
        (
            Control::endpoint(endpoint.address),
            format.rates.as_slice(),
            (1, 1),
        )
    };
    let read_only = clock.is_some_and(|clock| !clock.writable);
    let capture_rate = |rate| format.capture_rate(rate, microframes, ratio, read_only);
    let rate = if read_only {
        uac::validate_rate(control.frequency(file)?, ranges, true)?
    } else {
        let rates = std::iter::once(selected)
            .chain(format.fallback_rates(ranges, selected, microframes, ratio))
            .map(|rate| rate.clock);
        uac::negotiate_rate(
            rates,
            |rate| control.set_frequency(file, rate).map_err(format_error),
            || match control.frequency(file) {
                Ok(rate) => {
                    let rate = uac::validate_rate(rate, ranges, false)?;
                    capture_rate(rate)?;
                    Ok(Some(rate))
                }
                Err(error) if error.raw_os_error() == Some(libc::EPIPE) => Ok(None),
                Err(error) => Err(format_error(error)),
            },
        )?
    };
    let rate = capture_rate(rate)?;
    if clock.is_some() {
        usbfs::alternate(file, endpoint.interface, endpoint.alt)?;
    }
    Ok(rate)
}

impl Drop for Input {
    fn drop(&mut self) {
        if let Some(interfaces) = &self.interfaces {
            let _ = usbfs::alternate(&interfaces.file, self.format.endpoint.interface, 0);
        }
    }
}

pub struct Stream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Volume {
    control: Control,
    ranges: Vec<VolumeRange>,
    min: i16,
    max: i16,
}

impl Volume {
    fn open(file: &File, control: Control) -> Option<Self> {
        let mut ranges = if control.version == Version::One {
            let read = |request| {
                let mut value = [0; 2];
                control.read(file, request, VOLUME, &mut value)?;
                Ok::<_, io::Error>(value)
            };
            vec![VolumeRange {
                min: i16::from_le_bytes(read(0x82).ok()?),
                max: i16::from_le_bytes(read(0x83).ok()?),
                step: u16::from_le_bytes(read(0x84).unwrap_or([1, 0])),
            }]
        } else {
            control
                .ranges::<6>(file, VOLUME)
                .ok()?
                .into_iter()
                .map(|[a, b, c, d, e, f]| VolumeRange {
                    min: i16::from_le_bytes([a, b]),
                    max: i16::from_le_bytes([c, d]),
                    step: u16::from_le_bytes([e, f]),
                })
                .collect()
        };
        ranges.retain(|range| range.min <= range.max);
        let min = ranges.iter().map(|range| range.min).min()?;
        let max = ranges.iter().map(|range| range.max).max()?;
        (min < max).then_some(Self {
            control,
            ranges,
            min,
            max,
        })
    }

    fn get(&self, file: &File) -> Option<f32> {
        let db = i16::from_le_bytes(self.control.get(file, VOLUME).ok()?);
        Some(uac::db_to_slider(db, self.min, self.max))
    }

    fn set(&self, file: &File, slider: f32, active: impl FnOnce() -> bool) -> Option<f32> {
        let target = uac::slider_to_db(slider, self.min, self.max);
        let db = self
            .ranges
            .iter()
            .map(|range| range.nearest(target))
            .min_by(|&a, &b| {
                (f32::from(a) - target)
                    .abs()
                    .total_cmp(&(f32::from(b) - target).abs())
            })?;
        if !active() {
            return None;
        }
        self.control.set(file, VOLUME, db.to_le_bytes()).ok()?;
        Some(uac::db_to_slider(db, self.min, self.max))
    }
}

struct VolumeChannels {
    volumes: Vec<Volume>,
    balance: Balance,
}

impl VolumeChannels {
    fn open(file: &File, controls: impl Iterator<Item = Control>) -> Option<Self> {
        let volumes: Vec<_> = controls
            .map(|control| Volume::open(file, control))
            .collect::<Option<_>>()?;
        (!volumes.is_empty()).then(|| Self {
            volumes,
            balance: Balance::default(),
        })
    }

    fn levels(&self, file: &File) -> Option<Vec<f32>> {
        self.volumes.iter().map(|volume| volume.get(file)).collect()
    }
}

pub struct InputLevel {
    interfaces: Weak<usbfs::Interfaces>,
    ac: uac::Control,
    terminal: u8,
    volumes: RefCell<HashMap<u8, Option<Rc<VolumeChannels>>>>,
}

impl InputLevel {
    fn open(interfaces: &Arc<usbfs::Interfaces>, ac: uac::Control, terminal: u8) -> Option<Self> {
        ac.has_features().then(|| Self {
            interfaces: Arc::downgrade(interfaces),
            ac,
            terminal,
            volumes: RefCell::default(),
        })
    }

    fn features(&self, file: &File) -> impl Iterator<Item = uac::Feature> {
        self.ac.features(self.terminal, |id| {
            Control::entity(&self.ac, id, 0).selected_pin(file)
        })
    }

    fn on_path(&self, file: &File, control: Control) -> bool {
        let [unit, _] = control.index.to_be_bytes();
        self.features(file).any(|feature| feature.unit == unit)
    }

    fn volumes(&self, file: &File) -> Option<Rc<VolumeChannels>> {
        self.features(file).find_map(|feature| {
            self.volumes
                .borrow_mut()
                .entry(feature.unit)
                .or_insert_with(|| {
                    VolumeChannels::open(file, feature_controls(&feature, &self.ac, VOLUME))
                        .map(Rc::new)
                })
                .clone()
        })
    }

    fn mutes(&self, file: &File) -> Option<Vec<Control>> {
        self.features(file).find_map(|feature| {
            let mutes: Vec<_> = feature_controls(&feature, &self.ac, MUTE).collect();
            (!mutes.is_empty()).then_some(mutes)
        })
    }

    pub fn volume(&self) -> Option<f32> {
        let interfaces = self.interfaces.upgrade()?;
        self.volumes(&interfaces.file)?
            .levels(&interfaces.file)?
            .into_iter()
            .reduce(f32::max)
    }

    pub fn muted(&self) -> Option<bool> {
        let interfaces = self.interfaces.upgrade()?;
        let mut all_muted = true;
        for control in self.mutes(&interfaces.file)? {
            let [muted] = control.get(&interfaces.file, MUTE).ok()?;
            all_muted &= muted != 0;
        }
        Some(all_muted)
    }

    pub fn set_volume(&self, target: f32, active: impl Fn() -> bool) -> Option<f32> {
        let interfaces = self.interfaces.upgrade()?;
        let channels = self.volumes(&interfaces.file)?;
        let levels = channels.levels(&interfaces.file)?;
        let scaled = channels.balance.scale(&levels, target);
        let mut loudest = Some(0.0_f32);
        for (volume, slider) in channels.volumes.iter().zip(scaled) {
            let applied = volume.set(&interfaces.file, slider, || {
                self.on_path(&interfaces.file, volume.control) && active()
            });
            loudest = loudest.zip(applied).map(|(a, b)| a.max(b));
        }
        loudest
    }

    pub fn set_muted(&self, muted: bool, active: impl Fn() -> bool) {
        if let Some(interfaces) = self.interfaces.upgrade()
            && let Some(mutes) = self.mutes(&interfaces.file)
        {
            for control in mutes {
                if !self.on_path(&interfaces.file, control) || !active() {
                    break;
                }
                let _ = control.set(&interfaces.file, MUTE, [u8::from(muted)]);
            }
        }
    }
}

fn feature_controls(
    feature: &uac::Feature,
    ac: &uac::Control,
    selector: u8,
) -> impl Iterator<Item = Control> {
    let master = feature.channels[0] & selector != 0;
    feature
        .channels
        .iter()
        .enumerate()
        .filter(move |&(channel, &mask)| mask & selector != 0 && (channel == 0) == master)
        .map(move |(channel, _)| Control::entity(ac, feature.unit, channel as u8))
}
