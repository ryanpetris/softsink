use crate::capture::{Mode, ModeInterval};
use crate::decode::{Color, Layout, PixelFormat};
use std::io;
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct Format {
    pub interface: u8,
    pub format: u8,
    pub frame: u8,
    pub mode: Mode,
    pub matrix: u8,
    max_frame_bytes: u32,
}

impl Format {
    pub fn color(self) -> Color {
        let (kr, kb) = match self.matrix {
            1 => (0.2126, 0.0722),
            2 => (0.30, 0.11),
            5 => (0.2122, 0.0865),
            _ => (0.299, 0.114),
        };
        Color {
            kr,
            kb,
            full_range: self.mode.pixel == PixelFormat::Mjpeg,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Endpoint {
    pub interface: u8,
    pub alt: u8,
    pub address: u8,
    pub bulk: bool,
    pub capacity: usize,
}

pub const MAX_ISO_PACKETS: usize = 32;

#[derive(Clone, Copy)]
pub struct QueueSize {
    pub transfer_bytes: usize,
    pub total_bytes: usize,
}

impl QueueSize {
    pub fn fill(self, mut submit: impl FnMut(usize) -> io::Result<usize>) -> io::Result<()> {
        let mut remaining = self.total_bytes;
        let mut bytes = self.transfer_bytes;
        while remaining > 0 {
            bytes = submit(bytes.min(remaining))?;
            remaining -= bytes;
        }
        Ok(())
    }
}

impl Endpoint {
    pub fn queue_size(self, payload: usize) -> QueueSize {
        if self.bulk {
            let bytes = payload.min(64 * 1024);
            return QueueSize {
                transfer_bytes: bytes,
                total_bytes: 32 * bytes,
            };
        }
        let packets = (256 * 1024 / self.capacity).clamp(1, MAX_ISO_PACKETS);
        let bytes = packets * self.capacity;
        // Queue up to 512 service intervals within the usbfs memory budget.
        let depth = (512 / packets).min(12 * 1024 * 1024 / bytes);
        QueueSize {
            transfer_bytes: bytes,
            total_bytes: depth * bytes,
        }
    }
}

#[derive(Default)]
pub struct Descriptors {
    pub formats: Vec<Format>,
    pub endpoints: Vec<Endpoint>,
    // Each video control header names its associated streaming interfaces.
    control_headers: Vec<(u8, u8, u16)>,
}

fn word(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

fn dword(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}

fn pixel_format(desc: &[u8]) -> Option<PixelFormat> {
    if desc[2] == 6 {
        return Some(PixelFormat::Mjpeg);
    }
    const GUID_SUFFIX: &[u8] = &[0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71];
    if desc.get(9..21) != Some(GUID_SUFFIX) {
        return None;
    }
    match &desc[5..9] {
        b"YUY2" => Some(PixelFormat::Yuyv),
        b"NV12" => Some(PixelFormat::Nv12),
        _ => None,
    }
}

fn frame_intervals(desc: &[u8]) -> Vec<u32> {
    let count = usize::from(desc[25]);
    if count != 0 {
        return desc
            .get(26..26 + 4 * count)
            .into_iter()
            .flat_map(|bytes| bytes.as_chunks::<4>().0)
            .map(|bytes| u32::from_le_bytes(*bytes))
            .filter(|&ticks| ticks != 0)
            .collect();
    }
    if desc.len() < 38 {
        return Vec::new();
    }
    let min = dword(&desc[26..]);
    let max = dword(&desc[30..]);
    let step = dword(&desc[34..]);
    if min == 0 || max < min {
        return Vec::new();
    }
    if step != 0 && (max - min) / step <= 256 {
        return (min..=max).step_by(step as usize).collect();
    }
    // Fine-grained ranges can contain millions of intervals.
    let default = dword(&desc[21..]);
    let mut intervals = vec![min];
    if default > min && default < max {
        intervals.push(default);
    }
    if max > min {
        intervals.push(max);
    }
    intervals
}

pub fn configuration(mut bytes: &[u8], active_config: u8) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let len = usize::from(*bytes.first()?);
        if len < 2 || len > bytes.len() {
            return None;
        }
        let (descriptor, rest) = bytes.split_at(len);
        bytes = rest;
        Some(descriptor)
    })
    .skip_while(move |desc| desc[1] != 2 || desc.get(5) != Some(&active_config))
    .skip(1)
    .take_while(|desc| desc[1] != 2)
}

impl Descriptors {
    pub fn parse(bytes: &[u8], active_config: u8) -> Self {
        let mut parsed = Self::default();
        let (mut interface, mut alt, mut video_subclass) = (0, 0, 0);
        let mut input = false;
        let mut pixel = None;
        let mut format = 0;
        let mut first_frame = 0;
        let mut streaming_endpoints = Vec::new();
        let mut companion = None;
        for desc in configuration(bytes, active_config) {
            let len = desc.len();
            let previous = companion.take();
            match desc[1] {
                4 if len >= 9 => {
                    interface = desc[2];
                    alt = desc[3];
                    video_subclass = if desc[5] == 14 { desc[6] } else { 0 };
                    pixel = None;
                    input = false;
                }
                0x24 if video_subclass == 1 && len >= 12 && desc[2] == 1 => {
                    if let Some(streams) = desc.get(12..12 + usize::from(desc[11])) {
                        parsed
                            .control_headers
                            .extend(streams.iter().map(|&id| (id, interface, word(&desc[3..]))));
                    }
                }
                0x24 if video_subclass == 2 && len >= 3 => match desc[2] {
                    1 if len >= 7 => {
                        input = true;
                        streaming_endpoints.push((interface, desc[6]));
                    }
                    4 | 6 if input && len >= 5 => {
                        format = desc[3];
                        first_frame = parsed.formats.len();
                        pixel = pixel_format(desc);
                    }
                    5 | 7 if len >= 26 => {
                        let Some(pixel) = pixel else { continue };
                        if (desc[2] == 7) != (pixel == PixelFormat::Mjpeg) {
                            continue;
                        }
                        let width = u32::from(word(&desc[5..]));
                        let height = u32::from(word(&desc[7..]));
                        if width == 0 || height == 0 {
                            continue;
                        }
                        for ticks in frame_intervals(desc) {
                            parsed.formats.push(Format {
                                interface,
                                format,
                                frame: desc[3],
                                matrix: 0,
                                max_frame_bytes: dword(&desc[17..]),
                                mode: Mode {
                                    pixel,
                                    width,
                                    height,
                                    interval: ModeInterval {
                                        numerator: ticks,
                                        denominator: 10_000_000,
                                    },
                                },
                            });
                        }
                    }
                    13 if len >= 6 && pixel.is_some() => {
                        for frame in &mut parsed.formats[first_frame..] {
                            frame.matrix = desc[5];
                        }
                    }
                    // Other format descriptors scope their own frames and color matching.
                    0x0a | 0x0c | 0x10 | 0x12 | 0x13 | 0x16 | 0x18 => pixel = None,
                    _ => {}
                },
                5 if video_subclass == 2 && len >= 7 => {
                    let kind = desc[3] & 3;
                    if !matches!(kind, 1 | 2) || desc[2] & 0x80 == 0 {
                        continue;
                    }
                    let packet = word(&desc[4..]);
                    let capacity = usize::from((packet & 2047) * (1 + ((packet >> 11) & 3)));
                    companion = Some(parsed.endpoints.len());
                    parsed.endpoints.push(Endpoint {
                        interface,
                        alt,
                        address: desc[2],
                        bulk: kind == 2,
                        capacity,
                    });
                }
                0x30 if len >= 6 => {
                    if let Some(index) = previous {
                        let ep = &mut parsed.endpoints[index];
                        if !ep.bulk {
                            ep.capacity = usize::from(word(&desc[4..]));
                        }
                    }
                }
                _ => {}
            }
        }
        parsed
            .endpoints
            .retain(|e| streaming_endpoints.contains(&(e.interface, e.address)) && e.capacity != 0);
        parsed
            .formats
            .retain(|f| parsed.endpoints.iter().any(|e| e.interface == f.interface));
        parsed
    }

    pub fn control_interface(&self, stream: u8) -> Option<u8> {
        self.control_headers
            .iter()
            .find(|h| h.0 == stream)
            .map(|h| h.1)
    }

    pub fn probe_length(&self, interface: u8) -> usize {
        match self
            .control_headers
            .iter()
            .find(|h| h.0 == interface)
            .map(|h| h.2)
        {
            Some(0x150..) => 48,
            Some(0x110..) => 34,
            _ => 26,
        }
    }

    pub fn negotiate(&self, requested: Format, probe: &mut [u8]) -> io::Result<Negotiated> {
        let probed = self
            .formats
            .iter()
            .find(|f| {
                f.interface == requested.interface && f.format == probe[2] && f.frame == probe[3]
            })
            .copied();
        let mut format = probed.unwrap_or(requested);
        let mode = &mut format.mode;
        mode.interval.numerator = dword(&probe[4..]);
        if mode.interval.numerator == 0 {
            return Err(io::Error::other("Invalid negotiated interval"));
        }
        let stride = match mode.pixel {
            PixelFormat::Yuyv => mode.width.div_ceil(2) * 4,
            PixelFormat::Nv12 => mode.width.div_ceil(2) * 2,
            PixelFormat::Mjpeg => 0,
        };
        let layout = Layout::raw(mode.pixel, mode.width, mode.height, stride);
        let frame_bytes = match layout {
            Some(layout) => layout
                .planes
                .into_iter()
                .flatten()
                .map(|plane| plane.stride as usize * plane.height as usize)
                .sum(),
            None => match dword(&probe[18..]) {
                bytes if probed.is_some() && bytes != 0 => bytes as usize,
                _ => format.max_frame_bytes as usize,
            },
        };
        if frame_bytes == 0
            || layout
                .is_some_and(|layout| frame_bytes > MAX_FRAME_BYTES || !layout.fits(frame_bytes))
        {
            return Err(io::Error::other("Invalid negotiated frame size"));
        }

        let endpoints = self
            .endpoints
            .iter()
            .filter(|ep| ep.interface == format.interface);
        let largest = endpoints
            .clone()
            .max_by_key(|ep| ep.capacity)
            .ok_or_else(|| io::Error::other("Missing streaming endpoint"))?;
        let mut payload = dword(&probe[22..]);
        let ep = if largest.bulk {
            if payload == 0 {
                return Err(io::Error::other("Invalid bulk payload size"));
            }
            largest
        } else {
            if payload >> 16 == 0xffff {
                payload &= 0xffff;
            }
            payload = payload.clamp(1, largest.capacity as u32);
            endpoints
                .filter(|ep| ep.capacity >= payload as usize)
                .min_by_key(|ep| ep.capacity)
                .unwrap()
        };
        if probed.is_some() {
            probe[18..22].copy_from_slice(&(frame_bytes as u32).to_le_bytes());
            probe[22..26].copy_from_slice(&payload.to_le_bytes());
        }
        Ok(Negotiated {
            format,
            layout,
            ep: *ep,
            payload: payload as usize,
            frame_bytes: frame_bytes.min(MAX_FRAME_BYTES),
        })
    }
}

const MAX_FRAME_BYTES: usize = 128 * 1024 * 1024;

pub struct Negotiated {
    pub format: Format,
    pub layout: Option<Layout>,
    pub ep: Endpoint,
    pub payload: usize,
    pub frame_bytes: usize,
}

fn mjpeg_length(data: &[u8]) -> Option<usize> {
    let mut rest = data.strip_prefix(&[0xff, 0xd8])?;
    let mut saw_scan = false;
    loop {
        if saw_scan {
            rest = &rest[rest.iter().position(|&b| b == 0xff)?..];
        }
        rest = rest.strip_prefix(&[0xff])?;
        while rest.first() == Some(&0xff) {
            rest = &rest[1..];
        }
        let (&marker, segment) = rest.split_first()?;
        rest = segment;
        match marker {
            0xd9 if saw_scan => return Some(data.len() - rest.len()),
            0x00 | 0xd0..=0xd7 if saw_scan => continue,
            0x01 => continue,
            0xc0..=0xcf | 0xda..=0xfe => {}
            _ => return None,
        }
        let length = usize::from(u16::from_be_bytes(*rest.first_chunk()?));
        if length < 2 {
            return None;
        }
        rest = rest.get(length..)?;
        saw_scan |= marker == 0xda;
    }
}

pub struct Frames {
    pixel: PixelFormat,
    limit: usize,
    id: Option<u8>,
    damaged: bool,
    unknown_loss: bool,
    data: Vec<u8>,
    began: Duration,
    pub ready: Vec<u8>,
    pub timestamp: Duration,
}

impl Frames {
    pub fn new(pixel: PixelFormat, limit: usize) -> Self {
        Self {
            pixel,
            limit,
            id: None,
            damaged: false,
            unknown_loss: false,
            data: Vec::new(),
            began: Duration::ZERO,
            ready: Vec::new(),
            timestamp: Duration::ZERO,
        }
    }

    pub fn lost_packet(&mut self) {
        self.damaged = true;
        self.unknown_loss = true;
    }

    fn finish(&mut self) {
        let complete = if self.pixel == PixelFormat::Mjpeg {
            if let Some(length) = mjpeg_length(&self.data) {
                self.data.truncate(length);
                true
            } else {
                false
            }
        } else {
            self.data.len() == self.limit
        };
        if !self.damaged && complete {
            std::mem::swap(&mut self.ready, &mut self.data);
            self.timestamp = self.began;
        }
        self.data.clear();
    }

    pub fn packet(&mut self, payload: &[u8], now: Duration) {
        if payload.is_empty() {
            return;
        }
        let Some(&flags) = payload.get(1) else {
            self.lost_packet();
            return;
        };
        let header = usize::from(payload[0]);
        if header < 2 {
            self.lost_packet();
            return;
        }
        let id = flags & 1;
        if self.id != Some(id) {
            self.finish();
            self.id = Some(id);
            // A packet with no readable FID can belong to either side of the boundary.
            self.damaged = self.unknown_loss;
            self.began = now;
        }
        self.unknown_loss = false;
        let optional = 4 * usize::from(flags & 4 != 0) + 6 * usize::from(flags & 8 != 0);
        if header < 2 + optional || header > payload.len() {
            self.damaged = true;
            return;
        }
        let data = &payload[header..];
        self.damaged |= flags & 0x40 != 0 || self.data.len() + data.len() > self.limit;
        if !self.damaged {
            self.data.extend_from_slice(data);
        }
        if flags & 2 != 0 {
            self.finish();
            self.id = None;
        }
    }
}

/// A bulk payload ends at the negotiated byte count or a short USB packet.
pub struct BulkPayload {
    maximum: usize,
    used: usize,
    partial: Vec<u8>,
    began: Duration,
}

impl BulkPayload {
    pub fn new(maximum: usize) -> Self {
        assert!(maximum > 0);
        Self {
            maximum,
            used: 0,
            partial: Vec::new(),
            began: Duration::ZERO,
        }
    }

    pub fn transfer(&mut self, mut bytes: &[u8], short: bool, frames: &mut Frames, now: Duration) {
        loop {
            let count = bytes.len().min(self.maximum - self.used);
            let (part, rest) = bytes.split_at(count);
            let total = self.used + count;
            let end = total == self.maximum || (short && rest.is_empty());
            if self.used == 0 && end {
                frames.packet(part, now);
            } else {
                if self.used == 0 {
                    self.began = now;
                }
                if total <= frames.limit + 255 {
                    self.partial.extend_from_slice(part);
                }
                if end {
                    if total <= frames.limit + 255 {
                        frames.packet(&self.partial, self.began);
                    } else {
                        frames.lost_packet();
                    }
                    self.partial.clear();
                }
            }
            self.used = if end { 0 } else { total };
            if rest.is_empty() {
                break;
            }
            bytes = rest;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(format: Format, payload: u32) -> [u8; 26] {
        let mut bytes = [0; 26];
        bytes[2] = format.format;
        bytes[3] = format.frame;
        bytes[4..8].copy_from_slice(&format.mode.interval.numerator.to_le_bytes());
        bytes[22..26].copy_from_slice(&payload.to_le_bytes());
        bytes
    }

    #[test]
    fn arkmicro_camera_modes_and_bandwidth() {
        // Configuration response from arkmicro_webcam.pcap, Wireshark issue 8414.
        let parsed = Descriptors::parse(include_bytes!("arkmicro-config.bin"), 1);
        assert_eq!(parsed.formats.len(), 20);
        let f = parsed.formats[0];
        assert_eq!((f.interface, f.format, f.frame), (1, 1, 1));
        assert_eq!(
            (f.mode.width, f.mode.height, f.mode.interval.numerator),
            (640, 480, 333333)
        );
        assert_eq!(f.mode.pixel, PixelFormat::Yuyv);
        assert!(!f.color().full_range);
        assert_eq!(parsed.probe_length(1), 26);
        assert_eq!(parsed.control_interface(1), Some(0));
        let ep = parsed.negotiate(f, &mut probe(f, 3000)).unwrap().ep;
        assert_eq!(
            (ep.alt, ep.address, ep.capacity, ep.bulk),
            (1, 0x83, 3000, false)
        );
    }

    #[test]
    fn cypress_mjpeg_and_superspeed_alternate_selection() {
        // Configuration response from Cypress_UVC.pcap, Wireshark issue 8414.
        let mut bytes = include_bytes!("cypress-config.bin").to_vec();
        let camera = Descriptors::parse(&bytes, 1);
        let frame = camera.formats[0];
        assert_eq!(frame.mode.pixel, PixelFormat::Mjpeg);
        assert_eq!((frame.mode.width, frame.mode.height), (176, 144));
        assert!(frame.color().full_range);
        let negotiated = camera.negotiate(frame, &mut probe(frame, 1025)).unwrap();
        assert_eq!(negotiated.frame_bytes, 153600);
        assert!(negotiated.layout.is_none());
        let mut control = probe(frame, 1024);
        control[18..22].copy_from_slice(&8192u32.to_le_bytes());
        assert_eq!(
            camera.negotiate(frame, &mut control).unwrap().frame_bytes,
            8192
        );
        bytes.extend_from_slice(&[
            9, 4, 1, 2, 1, 14, 2, 0, 0, 7, 5, 0x81, 1, 0, 4, 1, 6, 0x30, 2, 0, 0, 12,
        ]);
        let parsed = Descriptors::parse(&bytes, 1);
        for (reported, payload, alt) in [
            (0, 1, 1),
            (1024, 1024, 1),
            (1025, 1025, 2),
            (0xffff_0400, 1024, 1),
            (100_000, 3072, 2),
        ] {
            let mut control = probe(frame, reported);
            let selected = parsed.negotiate(frame, &mut control).unwrap();
            assert_eq!((selected.payload, selected.ep.alt), (payload, alt));
            assert_eq!(dword(&control[22..]), payload as u32);
        }
    }

    #[test]
    fn nv12_bulk_frames_and_continuous_intervals() {
        let mut bytes = include_bytes!("arkmicro-config.bin").to_vec();
        let guid = bytes.windows(4).position(|w| w == b"YUY2").unwrap();
        bytes[guid..guid + 4].copy_from_slice(b"NV12");
        let last = bytes.len() - 7;
        bytes[last + 3] = 2;
        let parsed = Descriptors::parse(&bytes, 1);
        assert_eq!(parsed.formats[0].mode.pixel, PixelFormat::Nv12);
        let f = parsed.formats[0];
        let negotiated = parsed.negotiate(f, &mut probe(f, 65536)).unwrap();
        assert!(negotiated.ep.bulk);
        assert_eq!(negotiated.frame_bytes, 640 * 480 * 3 / 2);
        assert_eq!(negotiated.payload, 65536);
        assert!(parsed.negotiate(f, &mut probe(f, 0)).is_err());
        assert!(Descriptors::parse(&bytes, 2).formats.is_empty());

        let mut frame = [0; 38];
        frame[26..30].copy_from_slice(&100u32.to_le_bytes());
        frame[30..34].copy_from_slice(&200u32.to_le_bytes());
        frame[34..38].copy_from_slice(&50u32.to_le_bytes());
        assert_eq!(frame_intervals(&frame), [100, 150, 200]);
    }

    #[test]
    fn recorded_payloads_strip_the_clock_header_and_finish_on_empty_eof() {
        // Packets 26 to 28 of Vaultmicro's tph_iso_0.txt usbmon recording.
        let bytes = include_bytes!("iso-frame-tail.bin");
        let mut frames = Frames::new(PixelFormat::Yuyv, 424);
        frames.packet(&bytes[..436], Duration::ZERO);
        frames.packet(&bytes[436..448], Duration::ZERO);
        assert!(frames.ready.is_empty());
        frames.packet(&bytes[448..], Duration::ZERO);
        assert_eq!(frames.ready, bytes[12..436]);
    }

    #[test]
    fn bulk_payloads_span_requests_and_end_on_size_short_packet_or_zlp() {
        let mut f = Frames::new(PixelFormat::Yuyv, 5);
        let mut bulk = BulkPayload::new(6);
        let now = Duration::ZERO;
        bulk.transfer(&[2, 0x80, 8, 9], false, &mut f, now);
        bulk.transfer(&[10, 11, 2, 0x82], false, &mut f, now);
        assert!(f.ready.is_empty());
        bulk.transfer(&[12], true, &mut f, now);
        assert_eq!(f.ready, [8, 9, 10, 11, 12]);
        let mut f = Frames::new(PixelFormat::Yuyv, 2);
        bulk.transfer(&[2, 0x83, 13, 14], false, &mut f, now);
        bulk.transfer(&[], true, &mut f, now);
        assert_eq!(f.ready, [13, 14]);
    }

    #[test]
    fn negotiated_indices_and_raw_size_come_from_the_same_frame() {
        let parsed = Descriptors::parse(include_bytes!("arkmicro-config.bin"), 1);
        let f = parsed.formats[0];
        for (index, size) in [(1, 640 * 480 * 2), (2, 352 * 288 * 2)] {
            for reported in [1u32, u32::MAX] {
                let mut control = probe(f, 1);
                control[3] = index;
                control[18..22].copy_from_slice(&reported.to_le_bytes());
                let selected = parsed.negotiate(f, &mut control).unwrap();
                assert_eq!((control[3], selected.format.frame), (index, index));
                assert_eq!(
                    (selected.frame_bytes, dword(&control[18..])),
                    (size, size as u32)
                );
                assert!(selected.layout.unwrap().fits(size));
            }
        }
    }

    #[test]
    fn unknown_probe_indices_use_the_requested_mode_and_preserve_the_response() {
        let parsed = Descriptors::parse(include_bytes!("arkmicro-config.bin"), 1);
        let f = *parsed.formats.iter().find(|f| f.frame == 2).unwrap();
        for indices in [[f.format, 99], [99, 1], [99, 99]] {
            let mut control = probe(f, 3000);
            control[2..4].copy_from_slice(&indices);
            let response = control;
            let selected = parsed.negotiate(f, &mut control).unwrap();
            assert_eq!(selected.format.mode, f.mode);
            assert_eq!(selected.frame_bytes, 352 * 288 * 2);
            assert_eq!(control, response);
        }
    }

    #[test]
    fn unknown_mjpeg_probe_indices_use_the_requested_frame_size() {
        let camera = Descriptors::parse(include_bytes!("cypress-config.bin"), 1);
        let frame = camera.formats[0];
        let mut control = probe(frame, 1024);
        control[3] = 99;
        control[18..22].copy_from_slice(&8192u32.to_le_bytes());
        let response = control;
        let selected = camera.negotiate(frame, &mut control).unwrap();
        assert_eq!(selected.frame_bytes, 153600);
        assert_eq!(control, response);
    }

    #[test]
    fn queue_sizes_bound_iso_allocations_and_buffer_bulk_transfers() {
        let mut ep = Endpoint {
            interface: 1,
            alt: 1,
            address: 0x81,
            bulk: false,
            capacity: 3072,
        };
        for (capacity, packets, depth) in [(3072, 32, 16), (32768, 8, 48), (49152, 5, 51)] {
            ep.capacity = capacity;
            let size = ep.queue_size(capacity);
            assert_eq!(
                (size.transfer_bytes, size.total_bytes),
                (packets * capacity, depth * packets * capacity)
            );
            assert!(size.transfer_bytes <= 256 * 1024 && size.total_bytes <= 12 * 1024 * 1024);
        }
        ep.bulk = true;
        for (payload, bytes) in [(512, 512), (1024 * 1024, 64 * 1024)] {
            let size = ep.queue_size(payload);
            assert_eq!((size.transfer_bytes, size.total_bytes), (bytes, 32 * bytes));
        }
    }

    #[test]
    fn smaller_iso_transfers_cover_the_initial_queue_and_refill_remainder() {
        let capacity = 49152;
        let ep = Endpoint {
            interface: 1,
            alt: 1,
            address: 0x81,
            bulk: false,
            capacity,
        };
        let size = ep.queue_size(capacity);
        let mut packets = Vec::new();
        size.fill(|bytes| {
            let count = bytes / capacity;
            let accepted = if packets.len() == 1 { count / 2 } else { count };
            packets.push(accepted);
            Ok(accepted * capacity)
        })
        .unwrap();
        assert_eq!(packets[0], 5);
        assert_eq!(&packets[1..], &[2; 125]);

        packets.clear();
        QueueSize {
            total_bytes: 3 * capacity,
            transfer_bytes: 2 * capacity,
        }
        .fill(|bytes| {
            packets.push(bytes / capacity);
            Ok(bytes)
        })
        .unwrap();
        assert_eq!(packets, [2, 1]);
    }

    #[test]
    fn timestamp_is_first_host_receipt_with_or_without_device_clocks() {
        let mut f = Frames::new(PixelFormat::Yuyv, 2);
        let first = Duration::from_secs(1);
        let mut packet = [0xff; 13];
        packet[..2].copy_from_slice(&[12, 0x8c]);
        f.packet(&packet, first);
        f.packet(&[2, 0x82, 2], first + Duration::from_millis(10));
        assert_eq!(f.timestamp, first);
    }

    #[test]
    fn incomplete_candidates_preserve_the_last_complete_raw_frame() {
        let mut f = Frames::new(PixelFormat::Yuyv, 2);
        let t = Duration::ZERO;
        f.packet(&[2, 2, 1, 2], t);
        f.packet(&[2, 3, 3], t);
        f.packet(&[2, 2, 3, 4, 5], t);
        f.packet(&[2, 0x43, 5, 6], t);
        assert_eq!(f.ready, [1, 2]);
    }

    #[test]
    fn mjpeg_requires_soi_scan_and_eoi_in_order() {
        let mut f = Frames::new(PixelFormat::Mjpeg, 32);
        let t = Duration::ZERO;
        f.packet(&[2, 0, 0xff, 0xd8, 0xff], t);
        f.packet(
            &[
                2, 2, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 7, 0xff, 0xd9, 123, 0, 0xff,
            ],
            t,
        );
        let good = [
            0xff, 0xd8, 0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 7, 0xff, 0xd9,
        ];
        assert_eq!(f.ready, good);
        for bad in [
            &[2, 3, 0xff, 0xda, 0xff, 0xd9][..],
            &[2, 2, 0xff, 0xd8, 0xff, 0xda],
            &[2, 3, 0xff, 0xd8, 0xff, 0xd9],
            &[2, 2, 0xff, 0xd8, 0xff, 0xd9, 0xff, 0xda],
        ] {
            f.packet(bad, t);
            assert_eq!(f.ready, good);
        }
    }

    #[test]
    fn mjpeg_skips_a_jpeg_thumbnail_in_an_app_segment() {
        let image = turbojpeg::Image {
            pixels: &[128][..],
            width: 1,
            height: 1,
            pitch: 1,
            format: turbojpeg::PixelFormat::GRAY,
        };
        let jpeg = turbojpeg::compress(image, 80, turbojpeg::Subsamp::Gray).unwrap();
        let mut frame = vec![0xff, 0xd8, 0xff, 0xe1];
        frame.extend_from_slice(&((jpeg.len() + 2) as u16).to_be_bytes());
        frame.extend_from_slice(&jpeg);
        assert_eq!(mjpeg_length(&frame), None);

        frame.extend_from_slice(&jpeg[2..jpeg.len() - 2]);
        assert_eq!(mjpeg_length(&frame), None);
        frame.extend_from_slice(&[0xff, 0xd9, 0, 123]);
        assert_eq!(mjpeg_length(&frame), Some(frame.len() - 2));
    }

    #[test]
    fn mjpeg_rejects_malformed_marker_segments() {
        for segment in [
            &[0xe1, 0][..],
            &[0xe1, 0, 1, 0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 0xff, 0xd9],
            &[0xe1, 0, 40, 0xff, 0xda, 0xff, 0xd9],
            &[0xe1, 0, 2, 7, 0xff, 0xda, 0xff, 0xd9],
            &[0xda, 0, 40, 0xff, 0xd9],
            &[0xda, 0, 4, 0xff, 0xd9],
            &[0x00, 0xff, 0xda, 0xff, 0xd9],
        ] {
            let mut frame = vec![0xff, 0xd8, 0xff];
            frame.extend_from_slice(segment);
            assert_eq!(mjpeg_length(&frame), None);
        }
    }

    #[test]
    fn mjpeg_skips_eoi_inside_a_comment_after_scan_data() {
        let mut frame = vec![
            0xff, 0xd8, 0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 7, 0xff, 0x00, 0xd9, 0xff, 0xd0, 0xff,
            0xfe, 0, 4, 0xff, 0xd9,
        ];
        assert_eq!(mjpeg_length(&frame), None);
        frame.extend_from_slice(&[0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 7, 0xff, 0xd9]);
        let length = frame.len();
        frame.extend_from_slice(&[0xff, 0xd9]);
        assert_eq!(mjpeg_length(&frame), Some(length));
    }

    #[test]
    fn loss_at_a_fid_change_and_malformed_optional_fields_damage_the_right_frame() {
        let mut f = Frames::new(PixelFormat::Yuyv, 2);
        let t = Duration::ZERO;
        f.packet(&[2, 0, 7], t);
        f.lost_packet();
        f.packet(&[2, 3, 1, 2], t);
        assert!(f.ready.is_empty());
        f.packet(&[2, 0, 3, 4], t);
        f.packet(&[2, 5], t);
        f.packet(&[2, 3, 5, 6], t);
        assert_eq!(f.ready, [3, 4]);
        f.packet(&[2, 2, 7, 8], t);
        assert_eq!(f.ready, [7, 8]);
    }
}
