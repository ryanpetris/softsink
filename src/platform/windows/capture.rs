use std::io;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_BUSY, ERROR_SHARING_VIOLATION};
use windows::Win32::Media::MediaFoundation::{self as mf, *};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface, Ref, implement};

use super::monotonic_now;
use crate::capture::{Captured, Mode, ModeInterval, Source};
use crate::decode::{Color, Layout, PixelFormat};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const PRESENCE_INTERVAL: Duration = Duration::from_secs(1);

struct Com;

impl Com {
    fn enter() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn startup() -> windows::core::Result<()> {
    // Media Foundation stays available while asynchronous reads may still finish.
    static STARTUP: OnceLock<windows::core::Result<()>> = OnceLock::new();
    STARTUP
        .get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) })
        .clone()
}

fn attributes(capacity: u32) -> windows::core::Result<IMFAttributes> {
    let mut attributes = None;
    unsafe { MFCreateAttributes(&mut attributes, capacity) }?;
    Ok(attributes.expect("MFCreateAttributes returns an attribute store"))
}

fn video_attributes(capacity: u32) -> windows::core::Result<IMFAttributes> {
    let attributes = attributes(capacity)?;
    unsafe {
        attributes.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
    }
    Ok(attributes)
}

fn string(attributes: &IMFAttributes, key: &GUID) -> Option<String> {
    let mut len = 0;
    let mut value = windows::core::PWSTR::null();
    unsafe {
        attributes
            .GetAllocatedString(key, &mut value, &mut len)
            .ok()?;
        let text = value.to_string().ok();
        CoTaskMemFree(Some(value.as_ptr().cast()));
        text
    }
}

pub fn devices() -> Vec<Source> {
    match Com::enter().and_then(|_com| enumerate()) {
        Ok(sources) => sources,
        Err(error) => {
            eprintln!("Could not list capture devices: {error}");
            Vec::new()
        }
    }
}

fn enumerate() -> windows::core::Result<Vec<Source>> {
    Ok(video_sources()?
        .iter()
        .filter_map(|entry| {
            Some(Source {
                id: symbolic_link(entry)?,
                name: string(entry, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)?,
            })
        })
        .collect())
}

fn symbolic_link(entry: &IMFActivate) -> Option<String> {
    string(
        entry,
        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    )
}

fn video_sources() -> windows::core::Result<Vec<IMFActivate>> {
    startup()?;
    let attributes = video_attributes(1)?;
    let mut entries = null_mut();
    let mut count = 0;
    unsafe {
        MFEnumDeviceSources(&attributes, &mut entries, &mut count)?;
    }
    // The array contains one owned reference per entry and uses the COM allocator.
    let sources = (0..count as usize)
        .filter_map(|index| unsafe { entries.add(index).read() })
        .collect();
    unsafe { CoTaskMemFree(Some(entries.cast())) };
    Ok(sources)
}

pub struct Device {
    id: String,
    samples: Receiver<ReadResult>,
    reader: IMFSourceReader,
    _com: Com,
}

pub fn open(source: &Source) -> io::Result<Device> {
    let com = Com::enter()?;
    startup()?;
    let (sender, samples) = mpsc::channel();
    let callback: IMFSourceReaderCallback = ReaderCallback(sender).into();
    let reader_attributes = attributes(3)?;
    let source_attributes = video_attributes(2)?;
    let reader = unsafe {
        reader_attributes.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)?;
        reader_attributes.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
        reader_attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
        source_attributes.SetString(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            &HSTRING::from(source.id.as_str()),
        )?;
        let source = MFCreateDeviceSource(&source_attributes)?;
        // After creation, the reader shuts down its source when released.
        let reader = match MFCreateSourceReaderFromMediaSource(&source, &reader_attributes) {
            Ok(reader) => reader,
            Err(error) => {
                let _ = source.Shutdown();
                return Err(error.into());
            }
        };
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(VIDEO, true)?;
        reader
    };
    Ok(Device {
        id: source.id.clone(),
        samples,
        reader,
        _com: com,
    })
}

impl Device {
    fn native_types(&self) -> impl Iterator<Item = io::Result<(Mode, IMFMediaType)>> {
        (0..)
            .map(|index| unsafe { self.reader.GetNativeMediaType(VIDEO, index) })
            .take_while(
                |result| !matches!(result, Err(error) if error.code() == MF_E_NO_MORE_TYPES),
            )
            .flat_map(|result| match result {
                Ok(media_type) => [&MF_MT_FRAME_RATE, &MF_MT_FRAME_RATE_RANGE_MAX].map(|rate| {
                    let mode = mode(&media_type, rate)?;
                    raw_layout(&media_type, mode).ok()?;
                    Some(Ok((mode, media_type.clone())))
                }),
                Err(error) => [Some(Err(capture_error(error))), None],
            })
            .flatten()
    }

    pub fn modes(&self) -> io::Result<Vec<Mode>> {
        let mut modes = Vec::new();
        for media_type in self.native_types() {
            let (mode, _) = media_type?;
            if !modes.contains(&mode) {
                modes.push(mode);
            }
        }
        Ok(modes)
    }

    pub fn start(self, requested: Mode) -> io::Result<Stream> {
        let (_, native) = self
            .native_types()
            .find(|result| !matches!(result, Ok((mode, _)) if *mode != requested))
            .ok_or_else(|| io::Error::other("Capture mode is unavailable"))??;
        let rate = (u64::from(requested.interval.denominator) << 32)
            | u64::from(requested.interval.numerator);
        let reader = self.reader.cast::<IMFSourceReaderEx>()?;
        unsafe {
            native.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            reader
                .SetNativeMediaType(VIDEO, &native)
                .map_err(capture_error)?;
        }
        let (mode, color, raw_layout) = self.format()?;
        Ok(Stream {
            mode,
            color,
            raw_layout,
            device: self,
            check_presence_at: None,
        })
    }

    fn format(&self) -> io::Result<(Mode, Color, Option<Layout>)> {
        let media_type =
            unsafe { self.reader.GetCurrentMediaType(VIDEO) }.map_err(capture_error)?;
        let mode = mode(&media_type, &MF_MT_FRAME_RATE)
            .ok_or_else(|| io::Error::other("Unsupported capture mode"))?;
        Ok((
            mode,
            color(&media_type, mode.pixel),
            raw_layout(&media_type, mode)?,
        ))
    }
}

fn mode(media_type: &IMFMediaType, rate: &GUID) -> Option<Mode> {
    let (subtype, size, rate) = unsafe {
        (
            media_type.GetGUID(&MF_MT_SUBTYPE).ok()?,
            media_type.GetUINT64(&MF_MT_FRAME_SIZE).ok()?,
            media_type.GetUINT64(rate).ok()?,
        )
    };
    let pixel = match subtype {
        mf::MFVideoFormat_MJPG => PixelFormat::Mjpeg,
        mf::MFVideoFormat_YUY2 => PixelFormat::Yuyv,
        mf::MFVideoFormat_NV12 => PixelFormat::Nv12,
        _ => return None,
    };
    let width = (size >> 32) as u32;
    let height = size as u32;
    let numerator = rate as u32;
    let denominator = (rate >> 32) as u32;
    if [width, height, numerator, denominator].contains(&0)
        || (pixel != PixelFormat::Mjpeg && !width.is_multiple_of(2))
        || (pixel == PixelFormat::Nv12 && !height.is_multiple_of(2))
    {
        return None;
    }
    Some(Mode {
        pixel,
        width,
        height,
        interval: ModeInterval {
            numerator,
            denominator,
        },
    })
}

fn color(media_type: &IMFMediaType, pixel: PixelFormat) -> Color {
    let matrix = unsafe { media_type.GetUINT32(&MF_MT_YUV_MATRIX) }.unwrap_or_default();
    let (kr, kb) = match MFVideoTransferMatrix(matrix as i32) {
        mf::MFVideoTransferMatrix_BT709 => (0.2126, 0.0722),
        mf::MFVideoTransferMatrix_SMPTE240M => (0.2122, 0.0865),
        mf::MFVideoTransferMatrix_BT2020_10 | mf::MFVideoTransferMatrix_BT2020_12 => {
            (0.2627, 0.0593)
        }
        _ => (0.299, 0.114),
    };
    let range = unsafe { media_type.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE) }.unwrap_or_default();
    let full_range =
        pixel == PixelFormat::Mjpeg || MFNominalRange(range as i32) == MFNominalRange_0_255;
    Color { kr, kb, full_range }
}

fn raw_layout(media_type: &IMFMediaType, mode: Mode) -> io::Result<Option<Layout>> {
    if mode.pixel == PixelFormat::Mjpeg {
        return Ok(None);
    }
    let stride = unsafe {
        match media_type.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
            Ok(value) => value as i32,
            Err(_) => {
                let subtype = media_type.GetGUID(&MF_MT_SUBTYPE)?;
                MFGetStrideForBitmapInfoHeader(subtype.data1, mode.width)?
            }
        }
    };
    let bytes_per_pixel = if mode.pixel == PixelFormat::Yuyv {
        2
    } else {
        1
    };
    if stride <= 0
        || mode
            .width
            .checked_mul(bytes_per_pixel)
            .is_none_or(|row| row > stride as u32)
    {
        return Err(io::Error::other("Unsupported capture stride"));
    }
    Ok(Layout::raw(
        mode.pixel,
        mode.width,
        mode.height,
        stride as u32,
    ))
}

struct MtaSample(IMFSample);

// SAFETY: The Media Foundation callback and the capture thread run in the same
// COM multithreaded apartment. The channel transfers the sample within that apartment.
unsafe impl Send for MtaSample {}

struct Sample {
    sample: Option<MtaSample>,
    arrived: Duration,
    check_format: bool,
}

type ReadResult = io::Result<Sample>;

fn capture_error(error: windows::core::Error) -> io::Error {
    let code = error.code();
    if code == MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED
        || code == HRESULT::from_win32(ERROR_BUSY.0)
        || code == HRESULT::from_win32(ERROR_SHARING_VIOLATION.0)
    {
        io::Error::new(io::ErrorKind::ResourceBusy, error)
    } else {
        error.into()
    }
}

#[implement(IMFSourceReaderCallback)]
struct ReaderCallback(Sender<ReadResult>);

impl IMFSourceReaderCallback_Impl for ReaderCallback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _: u32,
        flags: u32,
        _: i64,
        sample: Ref<IMFSample>,
    ) -> windows::core::Result<()> {
        let arrived = monotonic_now();
        let result = (|| {
            status.ok().map_err(capture_error)?;
            if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
                return Err(io::Error::other("Capture stream ended"));
            }
            let check_format = flags
                & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0
                    | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32
                != 0;
            Ok(Sample {
                sample: sample.as_ref().cloned().map(MtaSample),
                arrived,
                check_format,
            })
        })();
        let _ = self.0.send(result);
        Ok(())
    }

    fn OnFlush(&self, _: u32) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnEvent(&self, _: u32, event: Ref<IMFMediaEvent>) -> windows::core::Result<()> {
        if let Some(event) = event.as_ref() {
            let error = match MF_EVENT_TYPE(unsafe { event.GetType()? } as i32) {
                mf::MEVideoCaptureDevicePreempted => {
                    io::Error::new(io::ErrorKind::ResourceBusy, "Capture device was preempted")
                }
                mf::MEError | mf::MEVideoCaptureDeviceRemoved => unsafe { event.GetStatus() }
                    .and_then(HRESULT::ok)
                    .err()
                    .map_or_else(|| io::Error::other("Capture source failed"), capture_error),
                _ => return Ok(()),
            };
            let _ = self.0.send(Err(error));
        }
        Ok(())
    }
}

pub struct Stream {
    pub mode: Mode,
    pub color: Color,
    pub raw_layout: Option<Layout>,
    device: Device,
    check_presence_at: Option<Instant>,
}

impl Stream {
    fn request(&mut self) -> io::Result<()> {
        unsafe {
            self.device
                .reader
                .ReadSample(VIDEO, 0, None, None, None, None)
        }
        .map_err(capture_error)?;
        self.check_presence_at = Some(Instant::now() + PRESENCE_INTERVAL);
        Ok(())
    }

    pub fn next<'a>(
        &mut self,
        timeout: Duration,
        destination: impl FnOnce() -> &'a mut Vec<u8>,
    ) -> io::Result<Option<Captured>> {
        if self.check_presence_at.is_none() {
            self.request()?;
        }
        let received = match self.device.samples.recv_timeout(timeout) {
            Ok(result) => result?,
            Err(RecvTimeoutError::Timeout) => {
                if self
                    .check_presence_at
                    .is_some_and(|at| Instant::now() >= at)
                {
                    if video_sources().is_ok_and(|sources| {
                        sources.iter().all(|entry| {
                            symbolic_link(entry).is_some_and(|link| link != self.device.id)
                        })
                    }) {
                        return Err(io::Error::other("Capture device was removed"));
                    }
                    self.check_presence_at = Some(Instant::now() + PRESENCE_INTERVAL);
                }
                return Ok(None);
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("Capture callback disconnected"));
            }
        };
        let dequeued = monotonic_now();
        // The shared loop keeps the negotiated layout for the life of the stream.
        if received.check_format
            && self.device.format()? != (self.mode, self.color, self.raw_layout)
        {
            return Err(io::Error::other("Capture media type changed"));
        }
        self.request()?;
        let Some(MtaSample(sample)) = received.sample else {
            return Ok(None);
        };
        let arrived = received.arrived;
        // The device timestamp uses the QPC epoch. The regular sample time is stream-relative.
        let timestamp = unsafe { sample.GetUINT64(&MFSampleExtension_DeviceTimestamp) }
            .ok()
            .filter(|&ticks| ticks != 0)
            .map(|ticks| Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100))
            .filter(|&timestamp| timestamp <= arrived)
            .unwrap_or(arrived);
        let buffer = unsafe { sample.ConvertToContiguousBuffer() }?;
        if !copy_frame(&buffer, self.raw_layout, destination)? {
            return Ok(None);
        }
        Ok(Some(Captured {
            timestamp,
            dequeued,
        }))
    }

    pub fn stop(self) -> io::Result<()> {
        drop(self);
        Ok(())
    }
}

fn copy_frame<'a>(
    buffer: &IMFMediaBuffer,
    layout: Option<Layout>,
    destination: impl FnOnce() -> &'a mut Vec<u8>,
) -> io::Result<bool> {
    if let Some(layout) = layout
        && let Ok(surface) = buffer.cast::<IMF2DBuffer>()
    {
        let len = unsafe { surface.GetContiguousLength() }? as usize;
        if !layout.fits(len) {
            return Ok(false);
        }
        let bytes = destination();
        bytes.resize(len, 0);
        // Copy the packed image directly into the capture buffer.
        unsafe { surface.ContiguousCopyTo(bytes) }?;
        return Ok(true);
    }
    let mut data = null_mut();
    let mut len = 0;
    unsafe { buffer.Lock(&mut data, None, Some(&mut len)) }?;
    let len = len as usize;
    let ready = !data.is_null() && len > 0 && layout.is_none_or(|layout| layout.fits(len));
    if ready {
        let bytes = destination();
        bytes.clear();
        bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
    }
    unsafe { buffer.Unlock() }?;
    Ok(ready)
}
