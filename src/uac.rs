use crate::uvc::{Endpoint, MAX_ISO_PACKETS, QueueSize, configuration};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    One,
    Two,
}

pub fn read_ranges<const N: usize>(
    mut read: impl FnMut(&mut [u8]) -> io::Result<()>,
) -> io::Result<Vec<[u8; N]>> {
    let mut count = [0; 2];
    read(&mut count)?;
    let size = count.len() + usize::from(u16::from_le_bytes(count)) * N;
    if size == count.len() || size > usize::from(u16::MAX) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "Invalid USB audio control range size",
        ));
    }
    let mut data = vec![0; size];
    read(&mut data)?;
    if data[..count.len()] != count {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "USB audio control range changed",
        ));
    }
    Ok(data[count.len()..].as_chunks::<N>().0.to_vec())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateRange {
    pub min: u32,
    pub max: u32,
    pub step: u32,
}

impl RateRange {
    pub fn fixed(rate: u32) -> Self {
        Self {
            min: rate,
            max: rate,
            step: 0,
        }
    }

    pub fn contains(self, rate: u32) -> bool {
        (self.min..=self.max).contains(&rate) && (rate - self.min).is_multiple_of(self.step.max(1))
    }

    fn nearest(self, target: u32, limit: u32) -> Option<u32> {
        let max = self.max.min(limit);
        if self.min == 0 || self.min > max {
            return None;
        }
        let offset = target.clamp(self.min, max) - self.min;
        let step = self.step.max(1);
        let nearest = (u64::from(offset) + u64::from(step) / 2) / u64::from(step);
        let last = (max - self.min) / step;
        Some(self.min + step * nearest.min(u64::from(last)) as u32)
    }

    fn without(self, rate: u32) -> [Option<Self>; 2] {
        if !self.contains(rate) {
            return [Some(self), None];
        }
        [
            (self.min < rate).then(|| Self {
                max: rate - 1,
                ..self
            }),
            rate.checked_add(self.step.max(1))
                .filter(|&min| min <= self.max)
                .map(|min| Self { min, ..self }),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    pub capture: u32,
    pub clock: u32,
}

fn rate_preference(rate: u32) -> (bool, bool, u32) {
    (rate != 48_000, rate != 44_100, rate.abs_diff(48_000))
}

fn clock_targets((numerator, denominator): (u32, u32)) -> impl Iterator<Item = u64> {
    let num = u64::from(numerator);
    [48_000u64, 44_100].into_iter().flat_map(move |preferred| {
        let source = preferred * u64::from(denominator);
        // Consider both sides of the preferred rate in the clock domain.
        [source / num, source.div_ceil(num)]
    })
}

pub struct Format {
    pub endpoint: Endpoint,
    pub interval: u8,
    pub channels: u8,
    pub sample_bytes: u8,
    pub bits: u8,
    pub terminal: u8,
    pub rates: Vec<RateRange>,
    pub endpoint_rate_control: bool,
}

pub type Preference = ((bool, bool, u32), bool, bool, usize, u8);

impl Format {
    fn interval_us(&self, microframes: bool) -> usize {
        let base = if microframes { 125 } else { 1000 };
        base << (self.interval - 1)
    }

    fn frame_bytes(&self) -> usize {
        usize::from(self.channels) * usize::from(self.sample_bytes)
    }

    pub fn max_rate(&self, microframes: bool) -> u32 {
        let frames = self.endpoint.capacity / self.frame_bytes();
        (frames * 1_000_000 / self.interval_us(microframes)) as u32
    }

    pub fn capture_rate(
        &self,
        rate: u32,
        microframes: bool,
        ratio: (u32, u32),
        read_only: bool,
    ) -> io::Result<u32> {
        clock_rate(rate, ratio)
            .filter(|&rate| rate <= self.max_rate(microframes))
            .ok_or_else(|| {
                let kind = if read_only {
                    ErrorKind::WouldBlock
                } else {
                    ErrorKind::Unsupported
                };
                io::Error::new(kind, "USB audio rate exceeds the endpoint capacity")
            })
    }

    fn clock_limit(&self, microframes: bool, (numerator, denominator): (u32, u32)) -> u32 {
        let max = u64::from(self.max_rate(microframes));
        (max * u64::from(denominator) / u64::from(numerator)).min(u64::from(u32::MAX)) as u32
    }

    pub fn rate(&self, ranges: &[RateRange], microframes: bool, ratio: (u32, u32)) -> Option<Rate> {
        let limit = self.clock_limit(microframes, ratio);
        clock_targets(ratio)
            .flat_map(|goal| {
                ranges.iter().filter_map(move |range| {
                    let clock = range.nearest(goal.min(u64::from(limit)) as u32, limit)?;
                    let capture = clock_rate(clock, ratio)?;
                    Some(Rate { capture, clock })
                })
            })
            .min_by_key(|rate| rate_preference(rate.capture))
    }

    pub fn fallback_rates(
        &self,
        ranges: &[RateRange],
        selected: Rate,
        microframes: bool,
        ratio: (u32, u32),
    ) -> impl Iterator<Item = Rate> + '_ {
        let limit = self.clock_limit(microframes, ratio);
        let mut remaining = Vec::new();
        for &range in ranges {
            if range.step <= 1 && range.min < range.max {
                // A continuous range has no discrete list to try. Use its
                // bounds and the rates nearest the preferred frequencies.
                remaining.extend(
                    clock_targets(ratio)
                        .chain([u64::from(range.min), u64::from(range.max)])
                        .filter_map(|goal| range.nearest(goal.min(u64::from(limit)) as u32, limit))
                        .filter(|&rate| rate != selected.clock)
                        .map(RateRange::fixed),
                );
            } else {
                remaining.extend(range.without(selected.clock).into_iter().flatten());
            }
        }
        std::iter::from_fn(move || {
            let rate = self.rate(&remaining, microframes, ratio)?;
            remaining = remaining
                .drain(..)
                .flat_map(|range| range.without(rate.clock).into_iter().flatten())
                .collect();
            Some(rate)
        })
    }

    pub fn preference(&self, capture_rate: u32) -> Preference {
        (
            rate_preference(capture_rate),
            self.channels != 2,
            self.bits != 16,
            self.endpoint.capacity,
            self.endpoint.alt,
        )
    }

    pub fn queue_size(&self, microframes: bool) -> QueueSize {
        let packets = (4000 / self.interval_us(microframes)).clamp(1, MAX_ISO_PACKETS);
        let transfer_bytes = packets * self.endpoint.capacity;
        QueueSize {
            transfer_bytes,
            total_bytes: 8 * transfer_bytes,
        }
    }

    pub fn pcm<'a>(&self, packet: &'a [u8]) -> impl Iterator<Item = [f32; 2]> + 'a {
        let sample_bytes = usize::from(self.sample_bytes);
        let bits = self.bits;
        let mono = self.channels == 1;
        packet.chunks_exact(self.frame_bytes()).map(move |frame| {
            let left = pcm(&frame[..sample_bytes], bits);
            let right = if mono {
                left
            } else {
                pcm(&frame[sample_bytes..2 * sample_bytes], bits)
            };
            [left, right]
        })
    }
}

pub fn clock_rate(rate: u32, (numerator, denominator): (u32, u32)) -> Option<u32> {
    let den = u64::from(denominator);
    let rate = (u64::from(rate) * u64::from(numerator) + den / 2) / den;
    u32::try_from(rate).ok().filter(|&rate| rate != 0)
}

pub fn nonzero_rate(rate: u32) -> io::Result<u32> {
    if rate == 0 {
        return Err(io::Error::new(
            ErrorKind::WouldBlock,
            "USB audio clock is not ready",
        ));
    }
    Ok(rate)
}

pub fn validate_rate(rate: u32, ranges: &[RateRange], read_only: bool) -> io::Result<u32> {
    let rate = nonzero_rate(rate)?;
    if ranges.iter().any(|range| range.contains(rate)) {
        return Ok(rate);
    }
    if read_only {
        Err(io::Error::new(
            ErrorKind::WouldBlock,
            "USB audio clock rate changed",
        ))
    } else {
        Err(io::Error::new(
            ErrorKind::Unsupported,
            "USB audio rate is outside the supported range",
        ))
    }
}

pub fn negotiate_rate(
    rates: impl Iterator<Item = u32>,
    mut set: impl FnMut(u32) -> io::Result<()>,
    mut read: impl FnMut() -> io::Result<Option<u32>>,
) -> io::Result<u32> {
    let mut failure = io::Error::new(ErrorKind::Unsupported, "No supported USB audio rate");
    for rate in rates {
        match set(rate).and_then(|()| read().map(|actual| actual.unwrap_or(rate))) {
            Ok(actual) => return Ok(actual),
            Err(error) if error.kind() == ErrorKind::Unsupported => failure = error,
            Err(error) => return Err(error),
        }
    }
    read()?.ok_or(failure)
}

pub struct CaptureHealth {
    rate: Option<u32>,
    window: Option<(Instant, Duration, usize)>,
    failing_since: Option<Instant>,
}

impl CaptureHealth {
    pub fn new(rate: Option<u32>) -> Self {
        Self {
            rate,
            window: None,
            failing_since: None,
        }
    }

    pub fn observe(
        &mut self,
        now: Instant,
        has_success: bool,
        has_error: bool,
        frames: usize,
    ) -> io::Result<()> {
        if has_success {
            self.failing_since = None;
        } else if now.duration_since(*self.failing_since.get_or_insert(now))
            >= Duration::from_secs(1)
        {
            return Err(io::Error::other("USB audio packets keep failing"));
        }
        let Some(rate) = self.rate else {
            return Ok(());
        };
        let usable = frames != 0 && !has_error;
        let Some((last, elapsed, total)) = &mut self.window else {
            if usable {
                self.window = Some((now, Duration::ZERO, 0));
            }
            return Ok(());
        };
        // Each completion accounts for the interval since the previous one.
        let interval = now.duration_since(std::mem::replace(last, now));
        if !usable {
            return Ok(());
        }
        *total += frames;
        *elapsed += interval;
        if *elapsed >= Duration::from_secs(3) {
            let expected = f64::from(rate) * elapsed.as_secs_f64();
            let drift = (*total as f64 / expected - 1.0).abs();
            // Allow for completion batching as well as ordinary clock drift.
            if drift > 4.0 * crate::audio::MAX_DRIFT {
                return Err(io::Error::other("USB audio sample rate changed"));
            }
            self.window = Some((now, Duration::ZERO, 0));
        }
        Ok(())
    }
}

pub struct Function {
    pub control: Control,
    detach_owners: Arc<[Option<u8>; 256]>,
    pub formats: Vec<Format>,
}

pub struct OpenError<C> {
    pub error: io::Error,
    pub claims: Option<C>,
}

impl<C> From<io::Error> for OpenError<C> {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            claims: None,
        }
    }
}

pub fn try_functions<C, T>(
    functions: Vec<Function>,
    microframes: bool,
    held: &mut Option<(u8, C)>,
    mut open: impl FnMut(
        Function,
        Option<&C>,
        Option<Preference>,
    ) -> Result<(Preference, T, C), OpenError<C>>,
) -> io::Result<T> {
    // UAC2 clocks are readable only after claiming the control. Rank each
    // function by the best rate its descriptors and endpoint capacity allow.
    let any_rate = [RateRange {
        min: 1,
        max: u32::MAX,
        step: 1,
    }];
    let mut candidates: Vec<_> = functions
        .into_iter()
        .filter_map(|function| {
            let best = function
                .formats
                .iter()
                .filter_map(|format| {
                    let ranges = match function.control.version {
                        Version::One => format.rates.as_slice(),
                        Version::Two => &any_rate,
                    };
                    Some(format.preference(format.rate(ranges, microframes, (1, 1))?.capture))
                })
                .min()?;
            let new_claim = held
                .as_ref()
                .is_none_or(|(id, _)| *id != function.control.interface);
            Some(((new_claim, best), function))
        })
        .collect();
    let sole_candidate = candidates.len() == 1;
    candidates.sort_by_key(|(priority, _)| *priority);
    let mut best = None;
    let mut failure = None;
    for ((new_claim, bound), function) in candidates {
        let incumbent = best.as_ref().map(|(rank, _)| *rank);
        if incumbent.is_some_and(|rank| rank <= bound) {
            break;
        }
        let control = function.control.interface;
        if new_claim && incumbent.is_none() {
            // Release a failed retry before claiming another function for capture.
            *held = None;
        }
        let retry = held
            .as_ref()
            .filter(|(id, _)| *id == control)
            .map(|(_, claims)| claims);
        match open(function, retry, incumbent) {
            Ok((rank, input, claims)) if incumbent.is_none_or(|previous| rank < previous) => {
                best = Some((rank, input));
                *held = Some((control, claims));
            }
            Ok(_) => {}
            Err(OpenError { error, claims }) => {
                // A new claim would move this function to the front on retry.
                if !new_claim || sole_candidate {
                    *held = claims
                        .filter(|_| error.kind() != ErrorKind::Unsupported)
                        .map(|claims| (control, claims));
                }
                remember_error(&mut failure, error);
            }
        }
    }
    if let Some((_, input)) = best {
        return Ok(input);
    }
    Err(failure.unwrap_or_else(|| {
        io::Error::new(
            ErrorKind::Unsupported,
            "No supported USB PCM capture format",
        )
    }))
}

pub fn remember_error(previous: &mut Option<io::Error>, error: io::Error) {
    if previous
        .as_ref()
        .is_none_or(|e| e.kind() == ErrorKind::Unsupported)
        || error.kind() != ErrorKind::Unsupported
    {
        *previous = Some(error);
    }
}

#[derive(PartialEq, Eq)]
pub enum Driver {
    Audio,
    Unbound,
    Other,
    Unknown,
}

#[derive(Default)]
pub struct DriverRestore {
    release: BTreeSet<u8>,
    // Reconnect the control first so its driver can claim the streams.
    pub reconnect: BTreeSet<(bool, u8)>,
}

impl DriverRestore {
    pub fn detach(
        &mut self,
        function: &Function,
        id: u8,
        driver: impl Fn(u8) -> Driver,
        disconnect: impl Fn(u8) -> io::Result<()>,
    ) -> io::Result<()> {
        let control = function.control.interface;
        let mut bound = Vec::new();
        // snd-usb-audio shares one card across the device, including quirked
        // interfaces that the standard audio descriptors may not identify.
        for number in 0..=u8::MAX {
            match driver(number) {
                Driver::Audio if function.detach_owners[usize::from(number)] == Some(control) => {
                    bound.push(number);
                }
                Driver::Audio | Driver::Unknown => {
                    return Err(io::Error::new(
                        ErrorKind::Unsupported,
                        "Cannot isolate the USB audio function",
                    ));
                }
                Driver::Other | Driver::Unbound => {}
            }
        }
        if !bound.contains(&id) {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "USB interface belongs to another driver",
            ));
        }
        let result = disconnect(id);
        // A conditional disconnect-and-claim can unbind the driver before
        // usbfs reports a claim failure. Restore every observed unbinding.
        let detached = result.is_ok() || driver(id) == Driver::Unbound;
        for number in bound {
            if !detached && driver(number) != Driver::Unbound {
                continue;
            }
            self.reconnect.insert((number != control, number));
            if number != id && number != control && driver(number) == Driver::Audio {
                // A secondary interface can stay bound to the disconnected card.
                self.release.insert(number);
            } else {
                self.release.remove(&number);
            }
        }
        result
    }

    pub fn release_siblings(
        &mut self,
        driver: impl Fn(u8) -> Driver,
        disconnect: impl Fn(u8) -> io::Result<()>,
    ) {
        for id in std::mem::take(&mut self.release) {
            if driver(id) == Driver::Audio
                && (0..=u8::MAX).all(|n| match driver(n) {
                    Driver::Audio => self.reconnect.contains(&(true, n)),
                    Driver::Unknown => false,
                    _ => true,
                })
            {
                let _ = disconnect(id);
            }
        }
    }
}

pub struct Control {
    pub interface: u8,
    pub version: Version,
    descriptors: Vec<Vec<u8>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Feature {
    pub unit: u8,
    // Each channel starts with mute and volume bits, including master at index zero.
    pub channels: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Clock<'a> {
    Source { writable: bool },
    Selector(&'a [u8]),
    Multiplier(u8),
}

impl Control {
    fn entity(&self, id: u8) -> Option<&[u8]> {
        self.descriptors
            .iter()
            .map(Vec::as_slice)
            .find(|desc| desc.first().is_some_and(|&len| len >= 4) && desc[2] != 1 && desc[3] == id)
    }

    fn terminal(&self, id: u8) -> Option<&[u8]> {
        let desc = self.entity(id)?;
        // An IN stream carries the output terminal's USB streaming signal.
        (desc.len() >= 9 && desc[2] == 3 && desc[4..6] == [1, 1]).then_some(desc)
    }

    pub fn terminal_clock(&self, id: u8) -> Option<u8> {
        (self.version == Version::Two).then_some(*self.terminal(id)?.get(8)?)
    }

    pub fn clock(&self, id: u8) -> Option<Clock<'_>> {
        let desc = self.entity(id)?;
        match desc[2] {
            0x0a if desc.len() >= 8 && desc[5] & 1 != 0 => Some(Clock::Source {
                writable: desc[5] & 3 == 3,
            }),
            0x0b => Some(Clock::Selector(selector_inputs(desc, Version::Two)?)),
            0x0c if desc.len() >= 7 => Some(Clock::Multiplier(desc[4])),
            _ => None,
        }
    }

    pub fn has_features(&self) -> bool {
        self.descriptors.iter().any(|desc| desc.get(2) == Some(&6))
    }

    pub fn features(
        &self,
        terminal: u8,
        mut read_pin: impl FnMut(u8) -> io::Result<u8>,
    ) -> impl Iterator<Item = Feature> {
        let mut next = Some(terminal);
        let mut visited = [false; 256];
        std::iter::from_fn(move || {
            loop {
                let id = next.take()?;
                if std::mem::replace(&mut visited[usize::from(id)], true) {
                    return None;
                }
                let desc = self.entity(id)?;
                let sources = match (self.version, desc[2]) {
                    (_, 3) => desc.get(7..8),
                    (_, 4) => pins(desc, 4),
                    (_, 5) => selector_inputs(desc, self.version),
                    (_, 6) => desc.get(4..5),
                    (Version::One, 7 | 8) | (Version::Two, 8 | 9) => pins(desc, 6),
                    (Version::Two, 7) => desc.get(6..7),
                    (Version::Two, 0x0d) => desc.get(4..5),
                    _ => None,
                };
                next = match sources? {
                    [source] => Some(*source),
                    inputs if desc[2] == 5 => selected_source(inputs, || read_pin(id)).ok(),
                    // A branch-specific gain or mute cannot control the whole mix.
                    _ => None,
                };
                if desc[2] == 6
                    && let Some(channels) = feature_channels(desc, self.version)
                {
                    return Some(Feature { unit: id, channels });
                }
            }
        })
    }
}

pub fn selected_source(inputs: &[u8], read_pin: impl FnOnce() -> io::Result<u8>) -> io::Result<u8> {
    let invalid = || io::Error::new(ErrorKind::Unsupported, "Invalid USB audio selector pin");
    match inputs {
        [] => Err(invalid()),
        [source] => Ok(*source),
        _ => {
            let pin = read_pin()?;
            let index = pin.checked_sub(1).ok_or_else(invalid)?;
            inputs.get(usize::from(index)).copied().ok_or_else(invalid)
        }
    }
}

fn selector_inputs(desc: &[u8], version: Version) -> Option<&[u8]> {
    // The string index and UAC2 control bitmap follow the source IDs.
    let trailing = if version == Version::One { 1 } else { 2 };
    pins(desc.get(..desc.len().checked_sub(trailing)?)?, 4)
}

fn pins(desc: &[u8], offset: usize) -> Option<&[u8]> {
    let count = usize::from(*desc.get(offset)?);
    desc.get(offset + 1..offset + 1 + count)
}

fn feature_channels(desc: &[u8], version: Version) -> Option<Vec<u8>> {
    let (start, width) = match version {
        Version::One => (6, usize::from(*desc.get(5)?)),
        Version::Two => (5, 4),
    };
    let controls = desc.get(start..desc.len() - 1)?;
    if width == 0 || controls.is_empty() || controls.len() % width != 0 {
        return None;
    }
    Some(
        controls
            .chunks_exact(width)
            .map(|control| match version {
                Version::One => control[0] & 3,
                // Read-only controls leave their software counterparts available.
                Version::Two => {
                    u8::from(control[0] & 3 == 3) | (u8::from(control[0] & 12 == 12) << 1)
                }
            })
            .collect(),
    )
}

struct Interface<'a> {
    number: u8,
    alt: u8,
    subclass: u8,
    version: Option<Version>,
    descriptors: Vec<&'a [u8]>,
}

fn interface_owners(interfaces: &[Interface<'_>], associations: &[&[u8]]) -> [Option<u8>; 256] {
    let mut owners = [None; 256];
    let mut conflicting = [false; 256];
    let mut uac2_subclasses = [None; 256];
    for interface in interfaces {
        let subclass = match (interface.subclass, interface.version) {
            (1 | 2, Some(Version::Two)) | (3, _) => interface.subclass,
            _ => 0,
        };
        let entry = uac2_subclasses[usize::from(interface.number)].get_or_insert(subclass);
        if *entry != subclass {
            *entry = 0;
        }

        if interface.subclass == 1
            && interface.version == Some(Version::One)
            && let Some(collection) = class_descriptor(interface, 1).and_then(|d| pins(d, 7))
        {
            for &number in collection {
                let index = usize::from(number);
                if owners[index]
                    .replace(interface.number)
                    .is_some_and(|old| old != interface.number)
                {
                    conflicting[index] = true;
                }
            }
        }
    }

    // Every interface in a UAC2 collection belongs to exactly one IAD.
    let mut coverage = [0u8; 256];
    for iad in associations {
        for count in coverage.iter_mut().skip(iad[2].into()).take(iad[3].into()) {
            *count = count.saturating_add(1);
        }
    }
    for iad in associations {
        let first = iad[2];
        let Some(last) = iad[3].checked_sub(1).and_then(|n| first.checked_add(n)) else {
            continue;
        };
        let range = usize::from(first)..=usize::from(last);
        let subclasses = &uac2_subclasses[range.clone()];
        // UAC2 orders AudioControl, AudioStreaming, then MIDIStreaming.
        if iad[4..7] == [1, 0, 0x20]
            && subclasses[0] == Some(1)
            && subclasses[1..].iter().all(|s| matches!(s, Some(2 | 3)))
            && subclasses.is_sorted()
            && coverage[range.clone()].iter().all(|&count| count == 1)
            && owners[range.clone()].iter().all(Option::is_none)
        {
            // An overextended IAD can end in standalone MIDI. Only UAC1
            // explicitly names MIDI interfaces in the control header.
            let pcm_count = subclasses.partition_point(|&s| s != Some(3));
            owners[range][..pcm_count].fill(Some(first));
        }
    }
    for (owner, conflict) in owners.iter_mut().zip(conflicting) {
        if conflict {
            *owner = None;
        }
    }
    owners
}

pub fn parse(bytes: &[u8], active_config: u8, microframes: bool) -> Vec<Function> {
    let mut interfaces: Vec<Interface<'_>> = Vec::new();
    let mut associations = Vec::new();
    for desc in configuration(bytes, active_config) {
        match desc[1] {
            11 if desc.len() >= 8 => associations.push(desc),
            4 if desc.len() >= 9 => interfaces.push(Interface {
                number: desc[2],
                alt: desc[3],
                subclass: if desc[5] == 1 { desc[6] } else { 0 },
                version: match (desc[5], desc[7]) {
                    (1, 0) => Some(Version::One),
                    (1, 0x20) => Some(Version::Two),
                    _ => None,
                },
                descriptors: Vec::new(),
            }),
            4 => break,
            _ => {
                if let Some(interface) = interfaces.last_mut() {
                    interface.descriptors.push(desc);
                }
            }
        }
    }

    let owners = interface_owners(&interfaces, &associations);
    let mut detach_owners = [None; 256];
    let mut controls = BTreeSet::new();
    let mut roles = [None; 256];
    let mut ambiguous = BTreeSet::new();
    for interface in &interfaces {
        let n = usize::from(interface.number);
        let role = (interface.subclass, interface.version);
        if *roles[n].get_or_insert(role) != role {
            ambiguous.insert(n);
        }
        match interface.subclass {
            1 => {
                controls.insert(interface.number);
                detach_owners[n] = Some(interface.number);
            }
            2 | 3 => detach_owners[n] = owners[n],
            _ => {}
        }
    }
    let control_for = |index: usize, number: u8, version| {
        let owner = owners[usize::from(number)];
        let ac = match owner {
            Some(owner) => interfaces
                .iter()
                .find(|i| i.number == owner && i.subclass == 1),
            None if version == Version::Two => interfaces[..index]
                .iter()
                .rev()
                .find(|i| i.subclass == 1)
                .filter(|i| owners[usize::from(i.number)].is_none()),
            None => None,
        };
        ac.filter(|i| i.version == Some(version))
    };
    let mut streams: Vec<(Control, Vec<Format>)> = Vec::new();
    for (index, interface) in interfaces
        .iter()
        .enumerate()
        .filter(|(_, i)| i.subclass == 2)
    {
        let Some(version) = interface.version else {
            continue;
        };
        let Some(format) = parse_format(interface, version, microframes) else {
            continue;
        };
        let Some(ac) = control_for(index, interface.number, version)
            .filter(|ac| ac.number != interface.number)
        else {
            continue;
        };
        if let Some((control, formats)) = streams
            .iter_mut()
            .find(|(control, _)| control.interface == ac.number)
        {
            if control.version == version && control.terminal(format.terminal).is_some() {
                formats.push(format);
            }
            continue;
        }
        let control = Control {
            interface: ac.number,
            version,
            descriptors: ac
                .descriptors
                .iter()
                .copied()
                .filter(|d| d[1] == 0x24)
                .map(<[u8]>::to_vec)
                .collect(),
        };
        if control.terminal(format.terminal).is_some() {
            streams.push((control, vec![format]));
        }
    }
    // Without an IAD, a capture terminal linked to the sole control identifies
    // that PCM stream. MIDI has no matching capture terminal.
    if controls.len() == 1 {
        let covered = |n: u8| {
            associations
                .iter()
                .any(|iad| n.checked_sub(iad[2]).is_some_and(|offset| offset < iad[3]))
        };
        for (control, formats) in &streams {
            if control.version == Version::Two && !covered(control.interface) {
                for format in formats {
                    let n = format.endpoint.interface;
                    if !covered(n) {
                        detach_owners[usize::from(n)] = Some(control.interface);
                    }
                }
            }
        }
    }
    for n in ambiguous {
        detach_owners[n] = None;
    }
    let detach_owners = Arc::new(detach_owners);
    streams
        .into_iter()
        .map(|(control, formats)| Function {
            control,
            formats,
            detach_owners: Arc::clone(&detach_owners),
        })
        .collect()
}

fn class_descriptor<'a>(interface: &Interface<'a>, subtype: u8) -> Option<&'a [u8]> {
    interface
        .descriptors
        .iter()
        .copied()
        .find(|desc| desc[1] == 0x24 && desc.get(2) == Some(&subtype))
}

fn parse_format(interface: &Interface<'_>, version: Version, microframes: bool) -> Option<Format> {
    let general = class_descriptor(interface, 1)?;
    let format = class_descriptor(interface, 2)?;
    if format.get(3) != Some(&1) {
        return None;
    }
    let (channels, sample_bytes, bits) = match version {
        Version::One if general.get(5..7) == Some(&[1, 0]) => {
            (*format.get(4)?, *format.get(5)?, *format.get(6)?)
        }
        Version::Two if general.get(5) == Some(&1) && *general.get(6)? & 1 != 0 => {
            (*general.get(10)?, *format.get(4)?, *format.get(5)?)
        }
        _ => return None,
    };
    if channels == 0 || !(1..=4).contains(&sample_bytes) || !(1..=sample_bytes * 8).contains(&bits)
    {
        return None;
    }
    let (at, endpoint) = interface.descriptors.iter().enumerate().find(|(_, desc)| {
        desc[1] == 5
            && desc.len() >= 7
            && desc[2] & 0xf0 == 0x80
            && desc[2] & 0x0f != 0
            && matches!(desc[3] & 0x33, 1 | 0x21)
            && desc[6] <= 16
            && (!microframes || desc[6] != 0)
    })?;
    let packet = u16::from_le_bytes([endpoint[4], endpoint[5]]);
    let transactions = (packet >> 11) & 3;
    let after_endpoint = &interface.descriptors[at + 1..];
    let capacity = match after_endpoint.first() {
        Some(desc) if desc[1] == 0x30 && desc.len() >= 6 => u16::from_le_bytes([desc[4], desc[5]]),
        _ if transactions != 3 => (packet & 2047) * (1 + transactions),
        _ => return None,
    };
    if !(1..=49_152).contains(&capacity) {
        return None;
    }
    let rates = if version == Version::One {
        let count = usize::from(*format.get(7)?);
        if count == 0 {
            let min = triplet(format.get(8..11)?);
            let max = triplet(format.get(11..14)?);
            if min == 0 || max < min {
                return None;
            }
            vec![RateRange { min, max, step: 0 }]
        } else {
            let rates: Vec<_> = format
                .get(8..8 + 3 * count)?
                .as_chunks::<3>()
                .0
                .iter()
                .map(|bytes| triplet(bytes))
                .filter(|&rate| rate != 0)
                .map(RateRange::fixed)
                .collect();
            if rates.is_empty() {
                return None;
            }
            rates
        }
    } else {
        Vec::new()
    };
    let endpoint_rate_control = after_endpoint
        .iter()
        .take_while(|desc| desc[1] != 5)
        .any(|desc| {
            desc[1] == 0x25 && desc.get(2) == Some(&1) && desc.get(3).is_some_and(|b| b & 1 != 0)
        });
    Some(Format {
        endpoint: Endpoint {
            interface: interface.number,
            alt: interface.alt,
            address: endpoint[2],
            bulk: false,
            capacity: usize::from(capacity),
        },
        interval: endpoint[6].max(1),
        channels,
        sample_bytes,
        bits,
        terminal: *general.get(3)?,
        rates,
        endpoint_rate_control,
    })
}

fn triplet(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

fn pcm(sample: &[u8], bits: u8) -> f32 {
    // PCM is left-justified, including 24-bit audio in a four-byte subslot.
    let mut bytes = [0; 4];
    bytes[4 - sample.len()..].copy_from_slice(sample);
    let shift = 32 - bits;
    let value = (i32::from_le_bytes(bytes) >> shift) << shift;
    value as f32 / 2_147_483_648.0
}

#[derive(Clone, Copy)]
pub struct VolumeRange {
    pub min: i16,
    pub max: i16,
    pub step: u16,
}

impl VolumeRange {
    pub fn nearest(self, db: f32) -> i16 {
        let min = f32::from(self.min);
        let max = f32::from(self.max);
        let step = f32::from(self.step.max(1));
        let steps = ((db - min) / step)
            .round()
            .clamp(0.0, ((max - min) / step).floor());
        (min + steps * step) as i16
    }
}

pub fn db_to_slider(db: i16, min: i16, max: i16) -> f32 {
    if db <= min {
        return 0.0;
    }
    let db = f32::from(db.min(max)) - f32::from(max);
    10.0_f32.powf(db / (20.0 * 256.0)).cbrt()
}

pub fn slider_to_db(slider: f32, min: i16, max: i16) -> f32 {
    if slider <= 0.0 {
        return f32::from(min);
    }
    let db = f32::from(max) + 60.0 * 256.0 * slider.min(1.0).log10();
    db.max(f32::from(min))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn control_ranges_include_the_count_in_the_usb_length_limit() {
        for count in [0u16, 5461, 5462] {
            let mut lengths = Vec::new();
            let result = read_ranges::<12>(|data| {
                lengths.push(data.len());
                data[..2].copy_from_slice(&count.to_le_bytes());
                data[2..].fill(42);
                Ok(())
            });
            if count == 5461 {
                assert_eq!(lengths, [2, 65_534]);
                assert_eq!(result.unwrap(), vec![[42; 12]; usize::from(count)]);
            } else {
                assert_eq!(lengths, [2]);
                assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidData);
            }
        }
    }

    struct Claim<'a>(u8, &'a RefCell<BTreeSet<u8>>);

    impl<'a> Claim<'a> {
        fn new(control: u8, live: &'a RefCell<BTreeSet<u8>>) -> Self {
            assert!(live.borrow_mut().insert(control));
            Self(control, live)
        }
    }

    impl Drop for Claim<'_> {
        fn drop(&mut self) {
            assert!(self.1.borrow_mut().remove(&self.0));
        }
    }

    fn bytes(descriptors: &[&[u8]]) -> Vec<u8> {
        descriptors
            .iter()
            .flat_map(|desc| desc.iter().copied())
            .collect()
    }

    fn detach(function: &Function, id: u8, before: &[u8], after: &[u8]) -> DriverRestore {
        let bound = std::cell::Cell::new(before);
        let mut restore = DriverRestore::default();
        restore
            .detach(
                function,
                id,
                |n| {
                    if bound.get().contains(&n) {
                        Driver::Audio
                    } else {
                        Driver::Unbound
                    }
                },
                |_| {
                    bound.set(after);
                    Ok(())
                },
            )
            .unwrap();
        restore
    }

    #[test]
    fn uac1_uses_the_control_header_and_ignores_feedback() {
        let descriptors = bytes(&[
            &[9, 2, 9, 0, 0, 1, 0, 128, 50],
            &[9, 2, 0, 0, 3, 2, 0, 128, 50],
            &[9, 4, 3, 0, 0, 1, 1, 0, 0],
            &[9, 0x24, 1, 0, 1, 0, 0, 1, 5],
            &[12, 0x24, 2, 1, 1, 2, 0, 2, 3, 0, 0, 0],
            &[10, 0x24, 6, 2, 1, 1, 1, 2, 2, 0],
            &[9, 0x24, 3, 3, 1, 1, 0, 2, 0],
            &[9, 4, 5, 0, 0, 1, 2, 0, 0],
            &[9, 4, 5, 1, 2, 1, 2, 0, 0],
            &[7, 0x24, 1, 3, 0, 1, 0],
            &[14, 0x24, 2, 1, 2, 2, 16, 2, 0x44, 0xac, 0, 0x80, 0xbb, 0],
            &[7, 5, 0x81, 0x11, 4, 0, 1],
            &[9, 5, 0x82, 5, 0, 0x0a, 4, 0, 0],
            &[7, 0x25, 1, 1, 0, 0, 0],
            &[9, 4, 5, 2, 1, 1, 2, 0, 0],
            &[7, 0x24, 1, 3, 0, 1, 0],
            &[14, 0x24, 2, 1, 2, 3, 24, 0, 0, 0x7d, 0, 0, 0x77, 1],
            &[9, 5, 0x82, 5, 64, 2, 4, 0, 0],
            &[9, 2, 9, 0, 0, 3, 0, 128, 50],
        ]);
        assert!(parse(&descriptors, 1, true).is_empty());
        let streams = parse(&descriptors, 2, true);
        let [stream] = streams.as_slice() else {
            panic!("expected one audio function")
        };
        assert_eq!(stream.control.interface, 3);
        assert_eq!(stream.control.version, Version::One);
        assert_eq!(detach(stream, 3, &[3, 5], &[5]).release, [5].into());
        assert_eq!(
            stream
                .control
                .features(3, |_| unreachable!())
                .collect::<Vec<_>>(),
            [Feature {
                unit: 2,
                channels: vec![1, 2, 2]
            }]
        );
        let [first, second] = stream.formats.as_slice() else {
            panic!("expected two formats")
        };
        assert_eq!(first.endpoint.address, 0x82);
        assert_eq!(first.endpoint.interface, 5);
        assert_eq!(first.endpoint.capacity, 1024);
        assert_eq!(
            (
                first.interval,
                first.channels,
                first.sample_bytes,
                first.bits
            ),
            (4, 2, 2, 16)
        );
        assert!(first.endpoint_rate_control);
        assert_eq!(
            first.rates,
            [RateRange::fixed(44_100), RateRange::fixed(48_000)]
        );
        assert_eq!(
            second.rates,
            [RateRange {
                min: 32_000,
                max: 96_000,
                step: 0
            }]
        );
        assert_eq!(second.endpoint.alt, 2);
        assert!(!second.endpoint_rate_control);
        assert_eq!(first.queue_size(true).transfer_bytes, 4096);
    }

    #[test]
    fn keeps_both_capture_interfaces() {
        let descriptors = bytes(&[
            &[9, 2, 0, 0, 5, 1, 0, 128, 50],
            &[9, 4, 0, 0, 0, 1, 1, 0, 0],
            &[12, 0x24, 1, 0, 1, 0, 0, 4, 1, 2, 3, 4],
            &[9, 0x24, 3, 5, 1, 1, 0, 1, 0],
            &[9, 4, 1, 1, 1, 1, 2, 0, 0],
            &[7, 0x24, 1, 5, 0, 1, 0],
            &[11, 0x24, 2, 1, 2, 2, 16, 1, 0x44, 0xac, 0],
            &[7, 5, 0x81, 1, 200, 0, 1],
            &[9, 4, 2, 1, 1, 1, 2, 0, 0],
            &[7, 0x24, 1, 5, 0, 1, 0],
            &[11, 0x24, 2, 1, 2, 2, 16, 1, 0x80, 0xbb, 0],
            &[7, 5, 0x82, 1, 200, 0, 0],
            &[9, 4, 3, 0, 0, 1, 2, 0, 0],
            &[9, 4, 4, 0, 0, 1, 3, 0, 0],
        ]);
        let functions = parse(&descriptors, 1, false);
        let [function] = functions.as_slice() else {
            panic!("expected one audio function")
        };
        let restore = detach(function, 0, &[0, 1, 2, 3, 4], &[2, 4]);
        assert_eq!(restore.release, [2, 4].into());
        assert_eq!(
            restore.reconnect,
            [(false, 0), (true, 1), (true, 2), (true, 3), (true, 4)].into()
        );
        let mut formats: Vec<_> = function.formats.iter().collect();
        formats.sort_by_key(|format| {
            format.preference(format.rate(&format.rates, false, (1, 1)).unwrap().capture)
        });
        assert_eq!(formats.len(), 2);
        assert_eq!(
            (formats[0].endpoint.interface, formats[1].endpoint.interface),
            (2, 1)
        );
        assert_eq!(formats[0].interval, 1);
        assert_eq!(formats[0].max_rate(false), 50_000);
        assert_eq!(parse(&descriptors, 1, true)[0].formats.len(), 1);
    }

    fn uac2_descriptors(iads: &[&[u8]]) -> Vec<u8> {
        let mut descriptors = bytes(&[
            &[9, 2, 0, 0, 10, 1, 0, 128, 50],
            &[9, 4, 2, 0, 0, 1, 1, 0x20, 0],
            &[12, 0x24, 3, 3, 1, 1, 0, 1, 12, 0, 0, 0],
        ]);
        descriptors.extend(bytes(iads));
        descriptors.extend(bytes(&[
            &[9, 4, 4, 0, 0, 1, 1, 0x20, 0],
            &[8, 0x24, 0x0a, 10, 3, 3, 0, 0],
            &[8, 0x24, 0x0b, 11, 1, 10, 1, 0],
            &[7, 0x24, 0x0c, 12, 11, 5, 0],
            &[17, 0x24, 2, 1, 1, 2, 0, 12, 2, 3, 0, 0, 0, 0, 0, 0, 0],
            &[12, 0x24, 3, 3, 1, 1, 0, 1, 12, 0, 0, 0],
            &[9, 4, 5, 1, 1, 1, 2, 0x20, 0],
            &[16, 0x24, 1, 3, 0, 1, 1, 0, 0, 0, 2, 3, 0, 0, 0, 0],
            &[6, 0x24, 2, 1, 4, 24],
            &[7, 5, 0x83, 0x25, 0, 4, 1],
            &[6, 0x30, 0, 0, 0, 4],
            &[9, 4, 5, 2, 0, 1, 2, 0x20, 0],
            &[9, 4, 6, 0, 0, 1, 2, 0x20, 0],
            &[9, 4, 7, 0, 0, 1, 3, 0, 0],
            &[9, 4, 8, 0, 0, 1, 3, 0, 0],
            &[9, 4, 9, 0, 0, 1, 1, 0, 0],
            &[9, 0x24, 1, 0, 1, 0, 0, 1, 10],
            &[9, 4, 10, 0, 0, 1, 3, 0, 0],
            &[9, 2, 0, 0, 1, 2, 0, 128, 50],
            &[9, 4, 9, 0, 0, 1, 1, 0x20, 0],
        ]));
        descriptors
    }

    // Keep just the UAC2 control, its two PCM interfaces, and trailing MIDI.
    fn pcm_and_midi(iads: &[&[u8]]) -> Vec<u8> {
        let full = uac2_descriptors(&[]);
        let mut descriptors = vec![9, 2, 0, 0, 4, 1, 0, 128, 50];
        for iad in iads {
            descriptors.extend_from_slice(iad);
        }
        for d in configuration(&full, 1)
            .skip_while(|d| !(d[1] == 4 && d[2] == 4))
            .take_while(|d| !(d[1] == 4 && d[2] == 8))
        {
            descriptors.extend_from_slice(d);
        }
        descriptors
    }

    #[test]
    fn trailing_bound_midi_prevents_detach_even_inside_a_plausible_iad() {
        let iad: &[u8] = &[8, 11, 4, 4, 1, 0, 0x20, 0];
        let overlap: &[u8] = &[8, 11, 7, 1, 1, 0, 0x20, 0];
        for iads in [&[iad][..], &[][..], &[iad, overlap][..]] {
            let function = parse(&pcm_and_midi(iads), 1, true).pop().unwrap();
            for id in [4, 5] {
                let mut restore = DriverRestore::default();
                let error = restore
                    .detach(
                        &function,
                        id,
                        |n| match n {
                            4 | 5 | 7 => Driver::Audio,
                            _ => Driver::Unbound,
                        },
                        |_| panic!("detached a shared card"),
                    )
                    .unwrap_err();
                assert_eq!(error.kind(), ErrorKind::Unsupported);
                assert!(restore.reconnect.is_empty());
            }
        }
    }

    #[test]
    fn restores_pcm_and_leaves_independently_claimed_midi_alone() {
        let iad: &[u8] = &[8, 11, 4, 4, 1, 0, 0x20, 0];
        for iads in [&[iad][..], &[][..]] {
            let function = parse(&pcm_and_midi(iads), 1, true).pop().unwrap();
            let mut restore = DriverRestore::default();
            let control_bound = std::cell::Cell::new(true);
            let driver = |n| match n {
                4 if control_bound.get() => Driver::Audio,
                5 => Driver::Audio,
                7 => Driver::Other,
                _ => Driver::Unbound,
            };
            restore
                .detach(&function, 4, driver, |id| {
                    assert_eq!(id, 4);
                    control_bound.set(false);
                    Ok(())
                })
                .unwrap();
            assert_eq!(restore.reconnect, [(false, 4), (true, 5)].into());
            let released = std::cell::Cell::new(None);
            restore.release_siblings(driver, |id| {
                assert_eq!(released.replace(Some(id)), None);
                Ok(())
            });
            assert_eq!(released.get(), Some(5));
        }
    }

    #[test]
    fn restores_a_partial_detach_without_disconnecting_a_new_binding() {
        let iad: &[u8] = &[8, 11, 4, 4, 1, 0, 0x20, 0];
        let function = parse(&pcm_and_midi(&[iad]), 1, true).pop().unwrap();
        let mut restore = DriverRestore::default();
        let detached = std::cell::Cell::new(false);
        let driver = |n| match n {
            4 if !detached.get() => Driver::Audio,
            5 => Driver::Audio,
            7 if detached.get() => Driver::Audio,
            _ => Driver::Unbound,
        };
        assert!(
            restore
                .detach(&function, 4, driver, |_| {
                    detached.set(true);
                    Err(io::Error::other("claim failed after disconnect"))
                })
                .is_err()
        );
        assert_eq!(restore.reconnect, [(false, 4), (true, 5)].into());
        restore.release_siblings(driver, |_| panic!("detached with MIDI now bound"));
    }

    fn two_functions() -> Vec<Function> {
        let iad: &[u8] = &[8, 11, 4, 4, 1, 0, 0x20, 0];
        let mut descriptors = pcm_and_midi(&[iad]);
        descriptors[4] = 8;
        let second = descriptors.clone();
        for descriptor in configuration(&second, 1) {
            let mut d = descriptor.to_vec();
            match d[1] {
                4 | 11 => d[2] += 4,
                // The second function provides the preferred 16-bit format.
                0x24 if d.len() == 6 && d[2] == 2 => d[4..].copy_from_slice(&[2, 16]),
                _ => {}
            }
            descriptors.extend(d);
        }
        parse(&descriptors, 1, true)
    }

    #[test]
    fn skips_every_control_on_a_shared_alsa_card() {
        let mut attempts = Vec::new();
        let error = try_functions(
            two_functions(),
            true,
            &mut None,
            |function, _, incumbent| {
                assert!(incumbent.is_none());
                let id = function.control.interface;
                attempts.push(id);
                DriverRestore::default().detach(
                    &function,
                    id,
                    |n| match n {
                        4 | 5 | 8 | 9 => Driver::Audio,
                        _ => Driver::Unbound,
                    },
                    |_| panic!("detached a shared control"),
                )?;
                Ok((function.formats[0].preference(48_000), (), ()))
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
        assert_eq!(attempts, [8, 4]);
    }

    #[test]
    fn compares_configured_rates_and_releases_losing_claims() {
        for (uac2_rate, uac1_rate, expected, attempts) in [
            (48_000, Some(48_000), 8, &[8][..]),
            (16_000, Some(48_000), 4, &[8, 4]),
            (16_000, Some(16_000), 8, &[8, 4]),
            (16_000, None, 8, &[8, 4]),
        ] {
            let mut functions = two_functions();
            functions[0].control.version = Version::One;
            functions[0].formats[0].rates =
                vec![RateRange::fixed(48_000), RateRange::fixed(16_000)];
            let live = RefCell::new(BTreeSet::new());
            let mut held = None;
            let mut probes = Vec::new();
            let selected =
                try_functions(functions, true, &mut held, |function, retry, incumbent| {
                    let control = function.control.interface;
                    probes.push(control);
                    assert!(retry.is_none());
                    assert_eq!(incumbent.is_none(), control == 8);
                    let claim = Claim::new(control, &live);
                    let rate = if control == 8 {
                        uac2_rate
                    } else {
                        assert!(live.borrow().contains(&8));
                        uac1_rate.ok_or_else(|| io::Error::other("stream unavailable"))?
                    };
                    Ok((function.formats[0].preference(rate), control, claim))
                })
                .unwrap();
            assert_eq!(probes, attempts);
            assert_eq!(selected, expected);
            assert_eq!(*live.borrow(), [expected].into());
            drop(held);
            assert!(live.borrow().is_empty());
        }
    }

    #[test]
    fn retries_in_advertised_order_until_a_function_opens() {
        let live = RefCell::new(BTreeSet::new());
        let mut held = None;
        let mut attempts = Vec::new();
        for recovering in [false, true] {
            let result = try_functions(
                two_functions(),
                true,
                &mut held,
                |function, retry, incumbent| {
                    let control = function.control.interface;
                    attempts.push(control);
                    assert!(retry.is_none());
                    assert!(incumbent.is_none());
                    assert!(live.borrow().is_empty());
                    let claim = Claim::new(control, &live);
                    if recovering {
                        Ok((function.formats[0].preference(48_000), (), claim))
                    } else {
                        Err(OpenError {
                            error: io::Error::from(ErrorKind::WouldBlock),
                            claims: Some(claim),
                        })
                    }
                },
            );
            if recovering {
                result.unwrap();
                assert_eq!(*live.borrow(), [8].into());
            } else {
                assert_eq!(result.unwrap_err().kind(), ErrorKind::WouldBlock);
                assert!(held.is_none());
                assert!(live.borrow().is_empty());
            }
        }
        assert_eq!(attempts, [8, 4, 8]);
    }

    #[test]
    fn keeps_the_sole_viable_claim_through_initial_probe_failures() {
        let live = RefCell::new(BTreeSet::new());
        let mut held = None;
        let mut claim_count = 0;
        for outcome in [
            Err(ErrorKind::WouldBlock),
            Err(ErrorKind::TimedOut),
            Ok(()),
            Err(ErrorKind::Unsupported),
        ] {
            let mut functions = two_functions();
            functions[0].formats.clear();
            let result = try_functions(functions, true, &mut held, |function, retry, incumbent| {
                assert!(incumbent.is_none());
                let claim = retry.cloned().unwrap_or_else(|| {
                    claim_count += 1;
                    Rc::new(Claim::new(function.control.interface, &live))
                });
                match outcome {
                    Ok(()) => Ok((function.formats[0].preference(48_000), (), claim)),
                    Err(kind) => Err(OpenError {
                        error: io::Error::from(kind),
                        claims: Some(claim),
                    }),
                }
            });
            assert_eq!(result.map_err(|error| error.kind()), outcome);
            assert_eq!(held.is_none(), outcome == Err(ErrorKind::Unsupported));
            assert_eq!(live.borrow().is_empty(), held.is_none());
        }
        assert_eq!(claim_count, 1);
    }

    #[test]
    fn releases_a_reused_claim_if_claiming_the_stream_fails() {
        let mut held = Some((4, ()));
        let mut functions = two_functions();
        functions.retain(|function| function.control.interface == 4);
        let result: io::Result<()> =
            try_functions(functions, true, &mut held, |_, retry, incumbent| {
                assert!(retry.is_some());
                assert!(incumbent.is_none());
                Err(io::Error::from(ErrorKind::ResourceBusy).into())
            });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::ResourceBusy);
        assert!(held.is_none());
    }

    #[test]
    fn refuses_detach_when_a_binding_is_unknown_or_uses_an_audio_quirk() {
        let function = two_functions().pop().unwrap();
        for unknown in [false, true] {
            let error = DriverRestore::default()
                .detach(
                    &function,
                    8,
                    |n| match n {
                        8 => Driver::Audio,
                        15 if unknown => Driver::Unknown,
                        15 => Driver::Audio,
                        _ => Driver::Unbound,
                    },
                    |_| panic!("detached with an unidentified binding"),
                )
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Unsupported);
        }
    }

    #[test]
    fn uac2_binds_the_stream_to_its_function_and_clock() {
        let iad: &[u8] = &[8, 11, 4, 4, 1, 0, 0x20, 0];
        for iads in [&[iad][..], &[][..]] {
            let descriptors = uac2_descriptors(iads);
            let streams = parse(&descriptors, 1, true);
            let [stream] = streams.as_slice() else {
                panic!("expected one audio function")
            };
            assert_eq!(stream.control.interface, 4);
            assert_eq!(stream.control.version, Version::Two);
            assert_eq!(stream.control.terminal_clock(3), Some(12));
            assert_eq!(stream.control.clock(12), Some(Clock::Multiplier(11)));
            assert_eq!(stream.control.clock(11), Some(Clock::Selector(&[10])));
            assert_eq!(
                stream.control.clock(10),
                Some(Clock::Source { writable: true })
            );
            assert!(
                stream
                    .control
                    .features(3, |_| unreachable!())
                    .next()
                    .is_none()
            );
            let format = &stream.formats[0];
            assert_eq!(format.endpoint.interface, 5);
            assert_eq!(
                (format.channels, format.sample_bytes, format.bits),
                (2, 4, 24)
            );
            assert_eq!(format.endpoint.capacity, 1024);
            assert!(format.rates.is_empty());
        }
    }

    #[test]
    fn capture_features_follow_the_live_input() {
        let mut ac = Control {
            interface: 0,
            version: Version::One,
            descriptors: vec![
                vec![9, 0x24, 3, 9, 1, 1, 0, 8, 0],
                vec![8, 0x24, 6, 8, 7, 1, 1, 0],
                vec![8, 0x24, 5, 7, 2, 5, 6, 0],
                vec![8, 0x24, 6, 5, 1, 1, 2, 0],
                vec![8, 0x24, 6, 6, 2, 1, 2, 0],
            ],
        };
        assert!(ac.has_features());
        let units = |ac: &Control, pin: Option<u8>| {
            ac.features(9, |selector| {
                assert_eq!(selector, 7);
                pin.ok_or_else(|| io::Error::from(ErrorKind::Unsupported))
            })
            .map(|feature| feature.unit)
            .collect::<Vec<_>>()
        };
        assert_eq!(units(&ac, Some(2)), [8, 6]);
        assert_eq!(units(&ac, Some(1)), [8, 5]);
        for unknown in [None, Some(0), Some(3)] {
            assert_eq!(units(&ac, unknown), [8]);
        }
        ac.descriptors[2][2] = 4; // Both inputs feed a mixer.
        assert_eq!(
            ac.features(9, |_| unreachable!())
                .map(|f| f.unit)
                .collect::<Vec<_>>(),
            [8]
        );
        ac.descriptors[0][7] = 7;
        assert!(ac.features(9, |_| unreachable!()).next().is_none());
    }

    #[test]
    fn clock_selector_queries_only_multiple_pins() {
        assert_eq!(
            selected_source(&[17], || panic!("single clock queried")).unwrap(),
            17
        );
        assert_eq!(selected_source(&[17, 23], || Ok(2)).unwrap(), 23);
        for pin in [0, 3] {
            assert!(selected_source(&[17, 23], || Ok(pin)).is_err());
        }
        assert!(selected_source(&[], || unreachable!()).is_err());
    }

    fn format(channels: u8, bits: u8, sample_bytes: u8, capacity: usize, rate: u32) -> Format {
        Format {
            endpoint: Endpoint {
                interface: 1,
                alt: 1,
                address: 0x81,
                bulk: false,
                capacity,
            },
            interval: 1,
            channels,
            sample_bytes,
            bits,
            terminal: 1,
            rates: vec![RateRange::fixed(rate)],
            endpoint_rate_control: false,
        }
    }

    #[test]
    fn chooses_rate_channels_resolution_and_packet_size_in_order() {
        let formats = [
            format(2, 16, 2, 240, 32_000),
            format(2, 16, 2, 240, 44_100),
            format(1, 16, 2, 100, 48_000),
            format(2, 24, 3, 300, 48_000),
            format(2, 16, 2, 240, 48_000),
            format(2, 16, 2, 200, 48_000),
            format(2, 16, 2, 180, 48_000),
        ];
        let select = |formats: &[Format]| {
            formats
                .iter()
                .enumerate()
                .filter_map(|(index, format)| {
                    Some((index, format.rate(&format.rates, false, (1, 1))?))
                })
                .min_by_key(|&(index, rate)| formats[index].preference(rate.capture))
        };
        assert_eq!(
            select(&formats).unwrap(),
            (
                5,
                Rate {
                    capture: 48_000,
                    clock: 48_000
                }
            )
        );
        assert_eq!(select(&formats[..2]).unwrap().1.capture, 44_100);
        let range = RateRange {
            min: 20_000,
            max: 25_000,
            step: 1000,
        };
        assert_eq!(
            formats[5].rate(&[range], false, (2, 1)),
            Some(Rate {
                capture: 48_000,
                clock: 24_000
            })
        );
        let range = RateRange {
            min: 32_000,
            max: 96_000,
            step: 5000,
        };
        assert_eq!(
            formats[5].rate(&[range], false, (1, 1)).unwrap().capture,
            47_000
        );
        assert_eq!(formats[5].max_rate(false), 50_000);
        assert_eq!(clock_rate(24_000, (2, 1)), Some(48_000));
    }

    #[test]
    fn floors_the_clock_domain_capacity() {
        let format = format(2, 16, 2, 200, 0);
        assert_eq!(clock_rate(83_334, (3, 5)), Some(50_000));
        assert_eq!(
            format.rate(&[RateRange::fixed(83_334)], false, (3, 5)),
            None
        );
        assert!(
            format
                .rate(&[RateRange::fixed(83_333)], false, (3, 5))
                .is_some()
        );
    }

    #[test]
    fn rate_ranges_reject_values_between_steps() {
        let range = RateRange {
            min: 32_000,
            max: 48_000,
            step: 8_000,
        };
        assert!(range.contains(48_000));
        assert!(!range.contains(31_999));
        assert!(!range.contains(44_100));
    }

    #[test]
    fn tries_other_rates_in_preference_order_after_a_rejected_write() {
        let format = format(2, 16, 2, 200, 48_000);
        let ranges = [
            RateRange {
                min: 42_000,
                max: 48_000,
                step: 2_000,
            },
            RateRange::fixed(44_100),
            RateRange::fixed(96_000),
        ];
        let selected = format.rate(&ranges, false, (1, 1)).unwrap();
        let rates = std::iter::once(selected)
            .chain(format.fallback_rates(&ranges, selected, false, (1, 1)))
            .map(|rate| rate.clock);
        let mut attempted = Vec::new();
        let rate = negotiate_rate(
            rates,
            |rate| {
                attempted.push(rate);
                if rate == 42_000 {
                    Ok(())
                } else {
                    Err(ErrorKind::Unsupported.into())
                }
            },
            || Ok(Some(42_000)),
        )
        .unwrap();
        assert_eq!(attempted, [48_000, 44_100, 46_000, 44_000, 42_000]);
        assert_eq!(rate, 42_000);
    }

    #[test]
    fn reads_the_current_rate_when_writes_stall() {
        let ranges = [RateRange::fixed(48_000), RateRange::fixed(44_100)];
        let negotiate = |current| {
            negotiate_rate(
                [48_000, 44_100].into_iter(),
                |_| Err(ErrorKind::Unsupported.into()),
                || validate_rate(current, &ranges, false).map(Some),
            )
        };
        assert_eq!(negotiate(44_100).unwrap(), 44_100);
        assert_eq!(negotiate(0).unwrap_err().kind(), ErrorKind::WouldBlock);
        assert_eq!(
            negotiate(32_000).unwrap_err().kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            validate_rate(32_000, &ranges, true).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }

    #[test]
    fn read_only_clock_outside_endpoint_capacity_can_retry() {
        let format = format(2, 16, 2, 192, 0);
        assert_eq!(
            format.capture_rate(48_000, false, (1, 1), true).unwrap(),
            48_000
        );
        for (read_only, expected) in [
            (true, ErrorKind::WouldBlock),
            (false, ErrorKind::Unsupported),
        ] {
            assert_eq!(
                format
                    .capture_rate(96_000, false, (1, 1), read_only)
                    .unwrap_err()
                    .kind(),
                expected
            );
        }
    }

    #[test]
    fn read_only_clock_measures_drift_across_failed_and_empty_packets() {
        let start = Instant::now();
        for (opened, arriving, changed) in [
            (48_000, 47_760, false),
            (48_000, 44_100, true),
            (44_100, 48_000, true),
        ] {
            let mut health = CaptureHealth::new(Some(opened));
            for (second, success, error, frames) in [
                (0, true, false, arriving),
                (1, true, false, arriving),
                (2, false, true, 0),
                (3, true, false, arriving),
                (4, true, false, 0),
            ] {
                health
                    .observe(start + Duration::from_secs(second), success, error, frames)
                    .unwrap();
            }
            let result = health.observe(start + Duration::from_secs(5), true, false, arriving);
            assert_eq!(
                result.err().map(|error| error.kind()),
                changed.then_some(ErrorKind::Other)
            );
        }
    }

    #[test]
    fn successful_empty_packets_interrupt_the_error_streak() {
        let start = Instant::now();
        let mut health = CaptureHealth::new(Some(48_000));
        for (millis, success, error, frames) in [
            (0, true, false, 192),
            (900, false, true, 0),
            (1_000, true, false, 0),
            (4_000, true, false, 0),
            (4_004, true, false, 192),
            (4_008, false, true, 0),
            (5_004, false, true, 0),
        ] {
            health
                .observe(
                    start + Duration::from_millis(millis),
                    success,
                    error,
                    frames,
                )
                .unwrap();
        }
        assert_eq!(
            health
                .observe(start + Duration::from_millis(5_008), false, true, 0)
                .unwrap_err()
                .kind(),
            ErrorKind::Other
        );
    }

    #[test]
    fn pcm_is_signed_little_endian_and_keeps_only_complete_stereo_frames() {
        let mono = format(1, 16, 2, 0, 0);
        assert_eq!(
            mono.pcm(&[0, 0x80, 0, 0x40, 0x55]).collect::<Vec<_>>(),
            [[-1.0; 2], [0.5; 2]]
        );
        let packed = format(3, 24, 3, 0, 0);
        assert_eq!(
            packed.pcm(&[0, 0, 0xc0, 0, 0, 0x40, 0, 0, 0x20]).next(),
            Some([-0.5, 0.5])
        );
        for bits in [24, 32] {
            let padded = format(2, bits, 4, 0, 0);
            assert_eq!(
                padded.pcm(&[0, 0, 0, 0x80, 0, 0, 0, 0x20]).next(),
                Some([-1.0, 0.25])
            );
        }
    }

    #[test]
    fn hardware_volume_uses_cubic_amplitude_and_quantizes_db() {
        let range = VolumeRange {
            min: -24 * 256,
            max: 6 * 256,
            step: 128,
        };
        assert_eq!(db_to_slider(range.min, range.min, range.max), 0.0);
        assert_eq!(db_to_slider(range.max, range.min, range.max), 1.0);
        assert_eq!(
            range.nearest(slider_to_db(0.0, range.min, range.max)),
            range.min
        );
        assert_eq!(
            range.nearest(slider_to_db(1.0, range.min, range.max)),
            range.max
        );
        let quiet = -14 * 256;
        let slider = db_to_slider(quiet, range.min, range.max);
        assert!((slider.powi(3) - 0.1).abs() < 1e-6);
        assert_eq!(
            range.nearest(slider_to_db(slider, range.min, range.max)),
            quiet
        );
    }
}
