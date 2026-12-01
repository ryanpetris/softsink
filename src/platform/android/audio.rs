use super::{open_usb, usbfs, with_activity};
use crate::audio::{Balance, CaptureWriter};
use crate::capture::Source;
use crate::uac::{self, Clock, Format, RateRange, Version, VolumeRange};
use crate::uvc::QueueSize;
use std::collections::HashMap;
use std::error::Error;
use std::fs::File;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MUTE: u8 = 1;
const VOLUME: u8 = 2;
const FREQUENCY: u8 = 1;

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

pub fn paired_input(source: &Source) -> Option<impl FnOnce() -> InputResult> {
    has_sound_card(source).then_some(move || {
        let (input, level) = Input::open(source)?;
        Ok((input, cpal::default_host(), level))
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
    fn entity(ac: &uac::Control<'_>, entity: u8, channel: u8) -> Self {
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
            return Err(io::Error::other("Short USB audio control response"));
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
            return Err(io::Error::other("Short USB audio control write"));
        }
        Ok(())
    }

    fn ranges<const N: usize>(self, file: &File, selector: u8) -> io::Result<Vec<[u8; N]>> {
        let mut count = [0; 2];
        self.read(file, 2, selector, &mut count)?;
        let size = usize::from(u16::from_le_bytes(count)) * N;
        if size == 0 || size > 4094 {
            return Err(io::Error::other("Invalid USB audio control range size"));
        }
        let mut data = vec![0; size + 2];
        self.read(file, 2, selector, &mut data)?;
        if data[..2] != count {
            return Err(io::Error::other("USB audio control range changed"));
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
    fn read(file: &File, ac: &uac::Control<'_>, terminal: u8) -> Option<Self> {
        let mut id = ac.terminal_clock(terminal)?;
        let (mut numerator, mut denominator) = (1u32, 1u32);
        let mut visited = [false; 256];
        loop {
            if std::mem::replace(&mut visited[usize::from(id)], true) {
                return None;
            }
            let control = Control::entity(ac, id, 0);
            match ac.clock(id)? {
                Clock::Selector(inputs) => {
                    let [pin] = control.get(file, 1).ok()?;
                    id = *inputs.get(usize::from(pin.checked_sub(1)?))?;
                }
                Clock::Multiplier(source) => {
                    let num = u16::from_le_bytes(control.get(file, 1).ok()?);
                    let den = u16::from_le_bytes(control.get(file, 2).ok()?);
                    if num == 0 || den == 0 {
                        return None;
                    }
                    numerator = numerator.checked_mul(u32::from(num))?;
                    denominator = denominator.checked_mul(u32::from(den))?;
                    id = source;
                }
                Clock::Source { writable } => {
                    let ranges = control
                        .ranges::<12>(file, FREQUENCY)
                        .ok()
                        .unwrap_or_default();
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
                    if !writable || ranges.is_empty() {
                        let rate = u32::from_le_bytes(control.get(file, FREQUENCY).ok()?);
                        ranges = vec![RateRange::fixed(rate)];
                    }
                    return Some(Self {
                        control,
                        writable,
                        ratio: (numerator, denominator),
                        ranges,
                    });
                }
            }
        }
    }

    fn set_rate(&self, file: &File, requested: u32) -> io::Result<u32> {
        let set = if self.writable {
            self.control.set(file, FREQUENCY, requested.to_le_bytes())
        } else {
            Ok(())
        };
        let actual = self
            .control
            .get(file, FREQUENCY)
            .map(u32::from_le_bytes)
            .and_then(nonzero_rate);
        let rate = actual.or(set.map(|()| requested))?;
        uac::clock_rate(rate, self.ratio).ok_or_else(|| io::Error::other("Invalid USB clock rate"))
    }
}

fn endpoint_rate(file: &File, format: &Format, requested: u32) -> io::Result<u32> {
    let fixed = format.rates.len() == 1 && format.rates[0].min == format.rates[0].max;
    if fixed && !format.endpoint_rate_control {
        return Ok(requested);
    }
    let control = Control::endpoint(format.endpoint.address);
    let [low, middle, high, _] = requested.to_le_bytes();
    let set = control.set(file, FREQUENCY, [low, middle, high]);
    let actual = control
        .get(file, FREQUENCY)
        .map(|[low, middle, high]| u32::from_le_bytes([low, middle, high, 0]))
        .and_then(nonzero_rate);
    actual.or(set.map(|()| requested)).or_else(
        |error| {
            if fixed { Ok(requested) } else { Err(error) }
        },
    )
}

fn nonzero_rate(rate: u32) -> io::Result<u32> {
    if rate == 0 {
        return Err(io::Error::other("Invalid USB audio rate"));
    }
    Ok(rate)
}

pub struct Input {
    interfaces: Option<Arc<usbfs::Interfaces>>,
    format: Format,
    pub rate: u32,
    size: QueueSize,
}

impl Input {
    fn open(source: &Source) -> io::Result<(Self, Option<InputLevel>)> {
        let (file, bytes, config) = open_usb(source, jni::jni_str!("openAudio"))?;
        let mut stream = uac::parse(&bytes, config)
            .ok_or_else(|| io::Error::other("No USB PCM capture interface"))?;
        let microframes = usbfs::microframes(&file)?;
        let ac = &stream.control;
        let interfaces = Arc::new(usbfs::Interfaces::claim(
            file,
            Some(ac.interface),
            stream.interface,
        )?);
        let file = &interfaces.file;
        let mut clocks = HashMap::new();
        let (index, selected) = uac::choose_format(&stream.formats, |format| match ac.version {
            Version::One => format.rate(&format.rates, microframes, (1, 1)),
            Version::Two => {
                let clock = clocks
                    .entry(format.terminal)
                    .or_insert_with(|| ClockRates::read(file, ac, format.terminal))
                    .as_ref()?;
                format.rate(&clock.ranges, microframes, clock.ratio)
            }
        })
        .ok_or_else(|| io::Error::other("No supported USB PCM capture format"))?;
        let format = stream.formats.swap_remove(index);
        let endpoint = format.endpoint;
        let mut input = Self {
            interfaces: Some(Arc::clone(&interfaces)),
            size: format.queue_size(microframes),
            format,
            rate: selected.capture,
        };
        // UAC1 frequencies address the active endpoint. UAC2 frequencies address its clock.
        if let Some(clock) = clocks.get(&input.format.terminal).and_then(Option::as_ref) {
            input.rate = clock.set_rate(file, selected.clock)?;
        }
        usbfs::alternate(file, endpoint.interface, endpoint.alt)?;
        if ac.version == Version::One {
            input.rate = endpoint_rate(file, &input.format, selected.capture)?;
        }
        if input.rate == 0 || input.rate > input.format.max_rate(microframes) {
            return Err(io::Error::other(
                "USB audio rate exceeds the endpoint capacity",
            ));
        }
        let level = InputLevel::open(&interfaces, ac, input.format.terminal);
        Ok((input, level))
    }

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
                let active = |writer: &CaptureWriter| !stopped.load(Relaxed) && !writer.stopped();
                let interfaces = self.interfaces.take().expect("claimed audio interfaces");
                let endpoint = self.format.endpoint;
                let result =
                    usbfs::Queue::start(interfaces, endpoint, self.size, || active(&writer))
                        .and_then(|mut queue| {
                            let mut frames = Vec::new();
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
                                        if status == 0 || status == -libc::EXDEV {
                                            for packet in transfer.packets().flatten() {
                                                frames.extend(self.format.pcm(packet));
                                            }
                                        }
                                        writer.write(frames.iter().copied());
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

    fn set(&self, file: &File, slider: f32) {
        let target = uac::slider_to_db(slider, self.min, self.max);
        let db = self
            .ranges
            .iter()
            .map(|range| range.nearest(target))
            .min_by(|&a, &b| {
                (f32::from(a) - target)
                    .abs()
                    .total_cmp(&(f32::from(b) - target).abs())
            });
        if let Some(db) = db {
            let _ = self.control.set(file, VOLUME, db.to_le_bytes());
        }
    }
}

pub struct InputLevel {
    interfaces: Weak<usbfs::Interfaces>,
    volumes: Vec<Volume>,
    mutes: Vec<Control>,
    balance: Balance,
}

impl InputLevel {
    fn open(
        interfaces: &Arc<usbfs::Interfaces>,
        ac: &uac::Control<'_>,
        terminal: u8,
    ) -> Option<Self> {
        let file = &interfaces.file;
        let features = ac.features(terminal);
        let mut volumes = Vec::new();
        let mut mutes = Vec::new();
        for feature in &features {
            if volumes.is_empty() {
                volumes = feature_controls(feature, ac, VOLUME)
                    .map(|control| Volume::open(file, control))
                    .collect::<Option<Vec<_>>>()
                    .unwrap_or_default();
            }
            if mutes.is_empty() {
                mutes = feature_controls(feature, ac, MUTE).collect();
            }
        }
        (!volumes.is_empty() || !mutes.is_empty()).then(|| Self {
            interfaces: Arc::downgrade(interfaces),
            volumes,
            mutes,
            balance: Balance::default(),
        })
    }

    fn levels(&self, file: &File) -> Option<Vec<f32>> {
        if self.volumes.is_empty() {
            return None;
        }
        self.volumes.iter().map(|volume| volume.get(file)).collect()
    }

    pub fn volume(&self) -> Option<f32> {
        let interfaces = self.interfaces.upgrade()?;
        self.levels(&interfaces.file)?.into_iter().reduce(f32::max)
    }

    pub fn muted(&self) -> Option<bool> {
        let interfaces = self.interfaces.upgrade()?;
        if self.mutes.is_empty() {
            return None;
        }
        let mut all_muted = true;
        for &control in &self.mutes {
            let [muted] = control.get(&interfaces.file, MUTE).ok()?;
            all_muted &= muted != 0;
        }
        Some(all_muted)
    }

    pub fn set_volume(&self, target: f32) {
        if let Some(interfaces) = self.interfaces.upgrade()
            && let Some(levels) = self.levels(&interfaces.file)
        {
            let scaled = self.balance.scale(&levels, target);
            for (volume, slider) in self.volumes.iter().zip(scaled) {
                volume.set(&interfaces.file, slider);
            }
        }
    }

    pub fn set_muted(&self, muted: bool) {
        if let Some(interfaces) = self.interfaces.upgrade() {
            for &control in &self.mutes {
                let _ = control.set(&interfaces.file, MUTE, [u8::from(muted)]);
            }
        }
    }
}

fn feature_controls(
    feature: &uac::Feature,
    ac: &uac::Control<'_>,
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
