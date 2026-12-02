use std::io;
use std::ptr;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceDiscoverySession,
    AVCaptureDeviceFormat, AVCaptureDeviceInput, AVCaptureDevicePosition, AVCaptureOutput,
    AVCaptureSession, AVCaptureSessionErrorKey, AVCaptureSessionRuntimeErrorNotification,
    AVCaptureVideoDataOutput, AVCaptureVideoDataOutputSampleBufferDelegate, AVError,
    AVFoundationErrorDomain, AVMediaTypeVideo,
};
use objc2_core_foundation::{CFRetained, CFString, CFType, Type};
use objc2_core_media::{
    CMClock, CMSampleBuffer, CMSyncConvertTime, CMTime, CMVideoFormatDescriptionGetDimensions,
    kCMFormatDescriptionExtension_YCbCrMatrix, kCMVideoCodecType_JPEG,
    kCMVideoCodecType_JPEG_OpenDML,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRow, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferIsPlanar, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVImageBufferYCbCrMatrix_ITU_R_601_4,
    kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVImageBufferYCbCrMatrix_ITU_R_2020,
    kCVImageBufferYCbCrMatrix_SMPTE_240M_1995, kCVImageBufferYCbCrMatrixKey,
    kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVPixelFormatType_422YpCbCr8,
    kCVPixelFormatType_422YpCbCr8_yuvs, kCVReturnSuccess,
};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNotification, NSNotificationCenter, NSNumber, NSString,
};

use super::{authorize, duration, monotonic_now};
use crate::capture::{Captured, Mode, ModeInterval, Source};
use crate::decode::{Color, Layout, PixelFormat};

/// The transport type of a USB device, `kIOAudioDeviceTransportTypeUSB`.
const USB_TRANSPORT: i32 = i32::from_be_bytes(*b"usb ");

/// How long `start` waits for the first frame, which it checks against the
/// mode and whose attachments can carry the YCbCr matrix.
const FIRST_FRAME: Duration = Duration::from_secs(1);

/// The device formats AVFoundation receives uncompressed, in the order
/// `start` prefers them: those the output delivers unchanged come first, and
/// UVC devices send NV12 in video range.
const UNCOMPRESSED: [u32; 4] = [
    kCVPixelFormatType_422YpCbCr8_yuvs,
    kCVPixelFormatType_422YpCbCr8,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
];

pub fn camera_access_denied() -> bool {
    autoreleasepool(|_| {
        unsafe { AVMediaTypeVideo }.is_some_and(|media| {
            matches!(
                unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) },
                AVAuthorizationStatus::Denied | AVAuthorizationStatus::Restricted
            )
        })
    })
}

pub fn devices() -> Vec<Source> {
    autoreleasepool(|_| {
        let kinds =
            NSArray::from_slice(&[unsafe { objc2_av_foundation::AVCaptureDeviceTypeExternal }]);
        let discovery = unsafe {
            AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(
                &kinds,
                AVMediaTypeVideo,
                AVCaptureDevicePosition::Unspecified,
            )
        };
        // Lists USB cameras only, leaving out virtual and network cameras.
        unsafe { discovery.devices() }
            .iter()
            .filter(|device| unsafe { device.transportType() } == USB_TRANSPORT)
            .map(|device| Source {
                id: unsafe { device.uniqueID() }.to_string(),
                name: unsafe { device.localizedName() }.to_string(),
            })
            .collect()
    })
}

pub struct Device(Retained<AVCaptureDevice>);

pub fn open(source: &Source) -> io::Result<Device> {
    autoreleasepool(|_| {
        authorize(unsafe { AVMediaTypeVideo }, "Camera")?;
        unsafe { AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(&source.id)) }
            .map(Device)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Device is no longer available"))
    })
}

impl Device {
    pub fn modes(&self) -> io::Result<Vec<Mode>> {
        autoreleasepool(|_| {
            let mut modes = Vec::new();
            for format in unsafe { self.0.formats() } {
                for (mode, _) in format_modes(&format) {
                    // Formats that differ only in what AVFoundation converts
                    // from deliver the same mode.
                    if !modes.contains(&mode) {
                        modes.push(mode);
                    }
                }
            }
            Ok(modes)
        })
    }

    pub fn start(self, requested: Mode) -> io::Result<Stream> {
        autoreleasepool(|_| start(self.0, requested))
    }
}

fn start(device: Retained<AVCaptureDevice>, requested: Mode) -> io::Result<Stream> {
    let mut candidates: Vec<_> = unsafe { device.formats() }
        .iter()
        .filter_map(|format| {
            let (_, duration) = format_modes(&format)
                .into_iter()
                .find(|(mode, _)| *mode == requested)?;
            Some((format, duration))
        })
        .collect();
    candidates.sort_by_key(|(format, _)| rank(subtype(format)));

    let session = unsafe { AVCaptureSession::new() };
    let input =
        unsafe { AVCaptureDeviceInput::deviceInputWithDevice_error(&device) }.map_err(ns_error)?;
    let output = unsafe { AVCaptureVideoDataOutput::new() };
    let slot = Arc::new(Slot::default());
    let delegate = Delegate::new(Arc::clone(&slot));
    let queue = DispatchQueue::new("dev.petris.softsink.capture", None);
    unsafe {
        output.setAlwaysDiscardsLateVideoFrames(true);
        output.setSampleBufferDelegate_queue(
            Some(ProtocolObject::from_ref(&*delegate)),
            Some(&queue),
        );
        if !session.canAddInput(&input) || !session.canAddOutput(&output) {
            return Err(io::Error::other("Capture session rejected the device"));
        }
        session.addInput(&input);
        session.addOutput(&output);
    }

    // startRunning reports its NSError through the session's notification.
    let (report_error, errors) = mpsc::channel();
    let report = RcBlock::new(move |notification: ptr::NonNull<NSNotification>| {
        let info = unsafe { notification.as_ref() }.userInfo();
        if let Some(error) =
            info.and_then(|info| info.objectForKey(unsafe { AVCaptureSessionErrorKey }.as_ref()))
            && let Ok(error) = error.downcast::<NSError>()
        {
            let _ = report_error.send(ns_error(error));
        }
    });
    let observer = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(AVCaptureSessionRuntimeErrorNotification),
            Some(session.as_ref()),
            None,
            &report,
        )
    };
    let mut stream = Stream {
        mode: requested,
        color: Color {
            kr: 0.299,
            kb: 0.114,
            full_range: false,
        },
        raw_layout: Layout::raw(
            requested.pixel,
            requested.width,
            requested.height,
            packed(requested.pixel, requested.width),
        ),
        pixel_type: 0,
        clock: None,
        session,
        observer,
        errors,
        device,
        output,
        _delegate: delegate,
        queue,
        slot,
    };
    // A format can still fail after the output accepts it, for example when
    // its frames need more USB bandwidth than the bus has left, so the next
    // equivalent format gets a chance.
    let mut error = io::Error::other("Device no longer offers the mode");
    for (format, duration) in &candidates {
        match stream.run(format, *duration) {
            Ok(()) => return Ok(stream),
            Err(error) if error.kind() == io::ErrorKind::ResourceBusy => return Err(error),
            Err(failed) => {
                unsafe { stream.session.stopRunning() };
                // Callbacks already queued for the failed format finish
                // before the next one clears the slot.
                stream.queue.exec_sync(|| {});
                error = failed;
            }
        }
    }
    Err(error)
}

pub struct Stream {
    pub mode: Mode,
    pub color: Color,
    pub raw_layout: Option<Layout>,
    pixel_type: u32,
    /// The clock the session stamps frames with.
    clock: Option<Retained<CMClock>>,
    session: Retained<AVCaptureSession>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    errors: Receiver<io::Error>,
    device: Retained<AVCaptureDevice>,
    output: Retained<AVCaptureVideoDataOutput>,
    _delegate: Retained<Delegate>,
    /// The serial queue the delegate receives frames on.
    queue: DispatchRetained<DispatchQueue>,
    slot: Arc<Slot>,
}

impl Stream {
    /// Makes `format` the device's active format at `duration` and starts the
    /// session. Fails when the output cannot deliver the format, the session
    /// does not start, or the first frame does not match the mode.
    fn run(&mut self, format: &AVCaptureDeviceFormat, duration: CMTime) -> io::Result<()> {
        self.pixel_type = delivered(subtype(format));
        self.color = Color {
            kr: 0.299,
            kb: 0.114,
            full_range: self.pixel_type == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
        };
        // A frame left from another format would fail the check.
        self.slot.sample.lock().unwrap().take();
        self.errors.try_iter().for_each(drop);

        // The session replaces the active format with its preset's unless the
        // device stays locked until it runs.
        unsafe { self.device.lockForConfiguration() }.map_err(ns_error)?;
        let configured = self.configure(format, duration);
        if configured.is_ok() {
            unsafe { self.session.startRunning() };
        }
        unsafe { self.device.unlockForConfiguration() };
        configured?;
        if !unsafe { self.session.isRunning() } {
            return Err(self.session_error("Capture session did not start"));
        }
        self.clock = unsafe { self.session.synchronizationClock() };

        let mut matrix = unsafe {
            format
                .formatDescription()
                .extension(kCMFormatDescriptionExtension_YCbCrMatrix)
        }
        .as_deref()
        .and_then(coefficients);
        {
            // The frame stays in the slot for `next`.
            let first = self.slot.wait(FIRST_FRAME);
            // A session still running without a frame can belong to a slow
            // camera.
            if first.is_none() && !unsafe { self.session.isRunning() } {
                return Err(self.session_error("Capture session stopped"));
            }
            if let Some(buffer) = first.as_ref().and_then(Sample::image) {
                self.check(&buffer)?;
                matrix = matrix.or_else(|| {
                    unsafe { buffer.attachment(kCVImageBufferYCbCrMatrixKey, ptr::null_mut()) }
                        .as_deref()
                        .and_then(coefficients)
                });
            }
        }
        if let Some((kr, kb)) = matrix {
            self.color.kr = kr;
            self.color.kb = kb;
        }
        Ok(())
    }

    /// Sets the active format and frame durations, then sets the output up to
    /// deliver the format's pixel type at the mode's size. The device must be
    /// locked.
    fn configure(&self, format: &AVCaptureDeviceFormat, duration: CMTime) -> io::Result<()> {
        // The device applies the active format and frame durations when the
        // configuration commits, and the output's pixel types follow the
        // active format.
        unsafe {
            self.session.beginConfiguration();
            self.device.setActiveFormat(format);
            self.device.setActiveVideoMinFrameDuration(duration);
            self.device.setActiveVideoMaxFrameDuration(duration);
            self.session.commitConfiguration();
        }
        if !unsafe { self.output.availableVideoCVPixelFormatTypes() }
            .iter()
            .any(|available| available.as_u32() == self.pixel_type)
        {
            return Err(io::Error::other("Capture output cannot deliver the mode"));
        }
        // The size makes the output scale to the mode rather than pick a size
        // of its own.
        let keys: [&NSString; 3] = unsafe {
            [
                kCVPixelBufferPixelFormatTypeKey.as_ref(),
                kCVPixelBufferWidthKey.as_ref(),
                kCVPixelBufferHeightKey.as_ref(),
            ]
        };
        let values = [self.pixel_type, self.mode.width, self.mode.height].map(NSNumber::new_u32);
        let values: [&AnyObject; 3] = values.each_ref().map(|value| value.as_ref());
        let settings = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &values);
        unsafe { self.output.setVideoSettings(Some(&settings)) };
        Ok(())
    }

    /// Fails for a frame that does not match the mode.
    fn check(&self, buffer: &CVPixelBuffer) -> io::Result<()> {
        if CVPixelBufferGetPixelFormatType(buffer) == self.pixel_type
            && CVPixelBufferGetWidth(buffer) == self.mode.width as usize
            && CVPixelBufferGetHeight(buffer) == self.mode.height as usize
        {
            Ok(())
        } else {
            Err(mismatch())
        }
    }

    /// Requests a destination only when a frame can be copied out.
    pub fn next<'a>(
        &mut self,
        timeout: Duration,
        destination: impl FnOnce() -> &'a mut Vec<u8>,
    ) -> io::Result<Option<Captured>> {
        let Some(sample) = self.slot.wait(timeout).take() else {
            if !unsafe { self.device.isConnected() } {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "Device was disconnected",
                ));
            }
            if !unsafe { self.session.isRunning() } {
                return Err(self.session_error("Capture session stopped"));
            }
            return Ok(None);
        };
        let dequeued = monotonic_now();
        let (Some(buffer), Some(layout)) = (sample.image(), self.raw_layout) else {
            return Ok(None);
        };
        self.check(&buffer)?;
        if unsafe { CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly) }
            != kCVReturnSuccess
        {
            return Ok(None);
        }
        let planes: Vec<_> = layout
            .planes
            .iter()
            .flatten()
            .enumerate()
            .map(|(index, plane)| (plane, source_plane(&buffer, index)))
            .collect();
        let fits = planes.iter().all(|(plane, (base, stride, rows))| {
            !base.is_null()
                && *rows >= plane.height as usize
                && *stride >= (plane.width * plane.channels) as usize
        });
        if fits {
            let destination = destination();
            destination.clear();
            let (last, _) = planes.last().expect("raw layouts have planes");
            destination.resize(last.offset + (last.stride * last.height) as usize, 0);
            for (plane, (base, stride, _)) in &planes {
                let row = (plane.width * plane.channels) as usize;
                for y in 0..plane.height as usize {
                    let start = plane.offset + y * plane.stride as usize;
                    // The plane spans at least `rows` rows of `stride` bytes
                    // while the buffer stays locked.
                    let source = unsafe { std::slice::from_raw_parts(base.add(y * stride), row) };
                    destination[start..start + row].copy_from_slice(source);
                }
            }
        }
        unsafe { CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly) };
        if !fits {
            return Err(mismatch());
        }

        // A frame without a valid time on the host clock counts from when it
        // arrived.
        let timestamp = self
            .clock
            .as_ref()
            .and_then(|clock| {
                let stamped = unsafe { sample.buffer.presentation_time_stamp() };
                let host = unsafe { CMClock::host_time_clock() };
                duration(unsafe { CMSyncConvertTime(stamped, clock, &host) })
            })
            .unwrap_or(sample.arrived);
        Ok(Some(Captured {
            timestamp,
            dequeued,
        }))
    }

    /// Dropping the stream stops the session.
    pub fn stop(self) -> io::Result<()> {
        Ok(())
    }

    fn session_error(&self, message: &'static str) -> io::Error {
        self.errors
            .recv_timeout(FIRST_FRAME)
            .unwrap_or_else(|_| io::Error::other(message))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        autoreleasepool(|_| unsafe {
            NSNotificationCenter::defaultCenter().removeObserver(self.observer.as_ref());
            self.session.stopRunning();
            self.output.setSampleBufferDelegate_queue(None, None);
        });
    }
}

/// The newest frame the delegate received and the capture thread has not
/// taken yet.
#[derive(Default)]
struct Slot {
    sample: Mutex<Option<Sample>>,
    ready: Condvar,
}

impl Slot {
    fn wait(&self, timeout: Duration) -> MutexGuard<'_, Option<Sample>> {
        let sample = self.sample.lock().unwrap();
        self.ready
            .wait_timeout_while(sample, timeout, |sample| sample.is_none())
            .unwrap()
            .0
    }
}

struct Sample {
    buffer: CFRetained<CMSampleBuffer>,
    /// When the delegate received the frame, on the `monotonic_now` clock.
    arrived: Duration,
}

impl Sample {
    fn image(&self) -> Option<CFRetained<CVImageBuffer>> {
        unsafe { self.buffer.image_buffer() }
    }
}

// SAFETY: A delivered sample buffer is immutable, and Core Foundation
// reference counting is thread safe.
unsafe impl Send for Sample {}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "SoftsinkSampleDelegate"]
    #[ivars = Arc<Slot>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for Delegate {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn output(&self, _: &AVCaptureOutput, sample: &CMSampleBuffer, _: &AVCaptureConnection) {
            let slot = self.ivars();
            // Replacing a frame the capture thread has not taken yet returns
            // its buffer to the device's pool.
            *slot.sample.lock().unwrap() = Some(Sample {
                buffer: sample.retain(),
                arrived: monotonic_now(),
            });
            slot.ready.notify_one();
        }
    }
);

impl Delegate {
    fn new(slot: Arc<Slot>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(slot);
        unsafe { msg_send![super(this), init] }
    }
}

/// The base address, bytes per row, and rows of a locked buffer's plane.
fn source_plane(buffer: &CVPixelBuffer, index: usize) -> (*const u8, usize, usize) {
    if CVPixelBufferIsPlanar(buffer) {
        (
            CVPixelBufferGetBaseAddressOfPlane(buffer, index)
                .cast_const()
                .cast(),
            CVPixelBufferGetBytesPerRowOfPlane(buffer, index),
            CVPixelBufferGetHeightOfPlane(buffer, index),
        )
    } else if index == 0 {
        (
            CVPixelBufferGetBaseAddress(buffer).cast_const().cast(),
            CVPixelBufferGetBytesPerRow(buffer),
            CVPixelBufferGetHeight(buffer),
        )
    } else {
        (ptr::null(), 0, 0)
    }
}

/// The bytes per row of a frame copied out without padding.
fn packed(pixel: PixelFormat, width: u32) -> u32 {
    match pixel {
        PixelFormat::Yuyv => width.div_ceil(2) * 4,
        _ => width.div_ceil(2) * 2,
    }
}

fn subtype(format: &AVCaptureDeviceFormat) -> u32 {
    unsafe { format.formatDescription().media_sub_type() }
}

/// How `start` ranks device formats delivering the same mode, lowest first.
/// A format the device sends uncompressed needs no decoding, so it wins over
/// MJPEG, which wins over other compressed formats.
fn rank(subtype: u32) -> usize {
    UNCOMPRESSED
        .iter()
        .position(|&uncompressed| uncompressed == subtype)
        .unwrap_or(UNCOMPRESSED.len() + usize::from(!is_jpeg(subtype)))
}

fn is_jpeg(subtype: u32) -> bool {
    [kCMVideoCodecType_JPEG, kCMVideoCodecType_JPEG_OpenDML].contains(&subtype)
}

/// The pixel buffer format the output converts a device format into: 4:2:2
/// stays 4:2:2, and everything else arrives as NV12 in the range the device
/// sends. JPEG is full range.
fn delivered(subtype: u32) -> u32 {
    if [
        kCVPixelFormatType_422YpCbCr8,
        kCVPixelFormatType_422YpCbCr8_yuvs,
    ]
    .contains(&subtype)
    {
        kCVPixelFormatType_422YpCbCr8_yuvs
    } else if subtype == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange || is_jpeg(subtype) {
        kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
    } else {
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    }
}

fn pixel_format(pixel_type: u32) -> PixelFormat {
    if pixel_type == kCVPixelFormatType_422YpCbCr8_yuvs {
        PixelFormat::Yuyv
    } else {
        PixelFormat::Nv12
    }
}

/// The modes a device format delivers, one per frame rate range at its
/// fastest rate, with the frame duration to set for each.
fn format_modes(format: &AVCaptureDeviceFormat) -> Vec<(Mode, CMTime)> {
    let description = unsafe { format.formatDescription() };
    let size = unsafe { CMVideoFormatDescriptionGetDimensions(&description) };
    let (Ok(width), Ok(height)) = (u32::try_from(size.width), u32::try_from(size.height)) else {
        return Vec::new();
    };
    let pixel = pixel_format(delivered(subtype(format)));
    unsafe { format.videoSupportedFrameRateRanges() }
        .iter()
        .filter_map(|range| {
            let duration = unsafe { range.minFrameDuration() };
            let mode = Mode {
                pixel,
                width,
                height,
                interval: interval(duration)?,
            };
            Some((mode, duration))
        })
        .collect()
}

fn interval(duration: CMTime) -> Option<ModeInterval> {
    let value = u64::try_from(duration.value)
        .ok()
        .filter(|&value| value != 0)?;
    let scale = u64::try_from(duration.timescale)
        .ok()
        .filter(|&scale| scale != 0)?;
    let (mut a, mut b) = (value, scale);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    Some(ModeInterval {
        numerator: (value / a).try_into().ok()?,
        denominator: (scale / a).try_into().ok()?,
    })
}

/// The Kr and Kb coefficients of a YCbCr matrix tag.
fn coefficients(matrix: &CFType) -> Option<(f32, f32)> {
    let matrix = matrix.downcast_ref::<CFString>()?;
    unsafe {
        [
            (kCVImageBufferYCbCrMatrix_ITU_R_601_4, (0.299, 0.114)),
            (kCVImageBufferYCbCrMatrix_ITU_R_709_2, (0.2126, 0.0722)),
            (kCVImageBufferYCbCrMatrix_SMPTE_240M_1995, (0.2122, 0.0865)),
            (kCVImageBufferYCbCrMatrix_ITU_R_2020, (0.2627, 0.0593)),
        ]
    }
    .into_iter()
    .find(|(tag, _)| matrix == *tag)
    .map(|(_, coefficients)| coefficients)
}

fn mismatch() -> io::Error {
    io::Error::other("Device delivers frames that do not match the mode")
}

fn ns_error(error: Retained<NSError>) -> io::Error {
    let busy = unsafe { AVFoundationErrorDomain } == Some(&*error.domain())
        && matches!(
            AVError(error.code()),
            AVError::DeviceAlreadyUsedByAnotherSession
                | AVError::DeviceInUseByAnotherApplication
                | AVError::DeviceLockedForConfigurationByAnotherProcess
        );
    let message = error.localizedDescription().to_string();
    if busy {
        io::Error::new(io::ErrorKind::ResourceBusy, message)
    } else {
        io::Error::other(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_reduce_to_lowest_terms() {
        let interval = |value, timescale| {
            interval(CMTime {
                value,
                timescale,
                flags: objc2_core_media::CMTimeFlags::Valid,
                epoch: 0,
            })
        };
        let ntsc = ModeInterval {
            numerator: 1001,
            denominator: 60_000,
        };
        assert_eq!(interval(1001, 60_000), Some(ntsc));
        assert_eq!(interval(2002, 120_000), Some(ntsc));
        assert_eq!(interval(0, 60), None);
        assert_eq!(interval(1, 0), None);
    }

    #[test]
    fn formats_rank_unchanged_uncompressed_first_and_jpeg_before_other_codecs() {
        let ranked = [
            kCVPixelFormatType_422YpCbCr8_yuvs,
            kCVPixelFormatType_422YpCbCr8,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            kCMVideoCodecType_JPEG_OpenDML,
            u32::from_be_bytes(*b"avc1"),
        ];
        assert!(ranked.windows(2).all(|pair| rank(pair[0]) < rank(pair[1])));
        assert_eq!(
            rank(kCMVideoCodecType_JPEG),
            rank(kCMVideoCodecType_JPEG_OpenDML)
        );
    }

    #[test]
    fn jpeg_and_full_range_deliver_full_range_nv12() {
        for subtype in [
            kCMVideoCodecType_JPEG_OpenDML,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
        ] {
            assert_eq!(
                delivered(subtype),
                kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
            );
        }
        assert_eq!(
            delivered(kCVPixelFormatType_422YpCbCr8),
            kCVPixelFormatType_422YpCbCr8_yuvs
        );
        assert_eq!(
            delivered(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        );
    }
}
