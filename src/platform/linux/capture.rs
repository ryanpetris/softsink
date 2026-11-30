use std::io;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::time::Duration;

use v4l::buffer::Type;
use v4l::capability::Flags;
use v4l::device::Handle;
use v4l::frameinterval::FrameIntervalEnum;
use v4l::framesize::FrameSizeEnum;
use v4l::v4l_sys::*;
use v4l::v4l_sys::{
    v4l2_colorspace_V4L2_COLORSPACE_SMPTE240M as V4L2_COLORSPACE_SMPTE240M,
    v4l2_ycbcr_encoding_V4L2_YCBCR_ENC_709 as V4L2_YCBCR_ENC_709,
    v4l2_ycbcr_encoding_V4L2_YCBCR_ENC_DEFAULT as V4L2_YCBCR_ENC_DEFAULT,
    v4l2_ycbcr_encoding_V4L2_YCBCR_ENC_SMPTE240M as V4L2_YCBCR_ENC_SMPTE240M,
};
use v4l::v4l2::{self, vidioc::*};
use v4l::video::{Capture, capture::Parameters};
use v4l::{Device as V4lDevice, FourCC, Fraction, Memory};

use super::monotonic_now;
use crate::capture::{Captured, Mode, ModeInterval, Source};
use crate::decode::{Color, Layout, PixelFormat};

pub fn devices() -> Vec<Source> {
    let mut nodes = v4l::context::enum_devices();
    nodes.retain(|node| {
        node.path()
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("video"))
            .is_some_and(|index| index.parse::<usize>().is_ok())
    });
    nodes.sort_unstable_by_key(v4l::context::Node::index);
    nodes
        .into_iter()
        .filter_map(|node| {
            let path = node.path().to_str()?;
            let caps = V4lDevice::with_path(path).ok()?.query_caps().ok()?;
            (caps.driver == "uvcvideo" && caps.capabilities.contains(Flags::VIDEO_CAPTURE)).then(
                || Source {
                    id: path.to_owned(),
                    name: caps.card,
                },
            )
        })
        .collect()
}

pub struct Device(V4lDevice);

pub fn open(source: &Source) -> io::Result<Device> {
    V4lDevice::with_path(&source.id).map(Device)
}

impl Device {
    pub fn modes(&self) -> io::Result<Vec<Mode>> {
        let mut modes = Vec::new();
        for format in self.0.enum_formats()? {
            let Some(pixel) = pixel_format(format.fourcc) else {
                continue;
            };
            for size in self.0.enum_framesizes(format.fourcc)? {
                let FrameSizeEnum::Discrete(size) = size.size else {
                    continue;
                };
                for interval in
                    self.0
                        .enum_frameintervals(format.fourcc, size.width, size.height)?
                {
                    modes.push(Mode {
                        pixel,
                        width: size.width,
                        height: size.height,
                        interval: interval_from_v4l(match interval.interval {
                            FrameIntervalEnum::Discrete(interval) => interval,
                            FrameIntervalEnum::Stepwise(range) => range.min,
                        }),
                    });
                }
            }
        }
        Ok(modes)
    }

    pub fn start(self, requested: Mode) -> io::Result<Stream> {
        let handle = self.0.handle();
        let fd = handle.fd();
        let mut format = v4l2_format {
            type_: Type::VideoCapture as u32,
            ..unsafe { std::mem::zeroed() }
        };
        format.fmt.pix = v4l2_pix_format {
            width: requested.width,
            height: requested.height,
            pixelformat: fourcc(requested.pixel).into(),
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: VIDIOC_S_FMT takes a v4l2_format.
        unsafe { ioctl(fd, VIDIOC_S_FMT, &mut format) }?;
        // The stream type selects the single-planar member of the union.
        let format = unsafe { format.fmt.pix };
        let pixel = pixel_format(FourCC::from(format.pixelformat))
            .ok_or_else(|| io::Error::other("Unsupported capture format"))?;
        let interval = self
            .0
            .set_params(&Parameters::new(Fraction::new(
                requested.interval.numerator,
                requested.interval.denominator,
            )))?
            .interval;
        let mode = Mode {
            pixel,
            width: format.width,
            height: format.height,
            interval: interval_from_v4l(interval),
        };
        let color = color(format, pixel);
        let raw_layout = Layout::raw(pixel, mode.width, mode.height, format.bytesperline);

        // The driver drops a frame that arrives while it has no queued buffer, so
        // it needs a second one to fill while the first is copied out.
        let mut buffers = v4l2_requestbuffers {
            count: 2,
            type_: Type::VideoCapture as u32,
            memory: Memory::Mmap as u32,
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: VIDIOC_REQBUFS takes a v4l2_requestbuffers.
        unsafe { ioctl(fd, VIDIOC_REQBUFS, &mut buffers) }?;
        if buffers.count == 0 {
            return Err(io::Error::other("Driver allocated no capture buffers"));
        }
        let mapped = (0..buffers.count)
            .map(|index| Mapping::new(fd, index))
            .collect::<io::Result<Vec<_>>>()?;
        let mut kind = Type::VideoCapture as u32;
        // SAFETY: VIDIOC_STREAMON takes a 32-bit buffer type.
        unsafe { ioctl(fd, VIDIOC_STREAMON, &mut kind) }?;
        Ok(Stream {
            mode,
            color,
            raw_layout,
            mapped,
            handle,
        })
    }
}

pub struct Stream {
    pub mode: Mode,
    pub color: Color,
    pub raw_layout: Option<Layout>,
    mapped: Vec<Mapping>,
    handle: Arc<Handle>,
}

impl Stream {
    /// Requests a destination only when a frame can be copied out.
    pub fn next<'a>(
        &mut self,
        timeout: Duration,
        destination: impl FnOnce() -> &'a mut Vec<u8>,
    ) -> io::Result<Option<Captured>> {
        let fd = self.handle.fd();
        let timeout_ms = timeout.as_millis().try_into().unwrap_or(i32::MAX);
        match self.handle.poll(libc::POLLIN, timeout_ms) {
            Ok(0) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(None),
            result => result?,
        };

        let mut newest = None;
        for _ in 0..self.mapped.len() {
            let mut ready = buffer(0);
            // SAFETY: VIDIOC_DQBUF takes a v4l2_buffer.
            match unsafe { ioctl(fd, VIDIOC_DQBUF, &mut ready) } {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                result => result?,
            }
            let dequeued = monotonic_now();
            let used = ready.bytesused as usize;
            if ready.flags & V4L2_BUF_FLAG_ERROR != 0
                || used == 0
                || used > self.mapped[ready.index as usize].len
                || self.raw_layout.is_some_and(|layout| !layout.fits(used))
            {
                // SAFETY: VIDIOC_QBUF takes a v4l2_buffer.
                unsafe { ioctl(fd, VIDIOC_QBUF, &mut buffer(ready.index)) }?;
                continue;
            }
            if let Some((older, _)) = newest.replace((ready, dequeued)) {
                // SAFETY: VIDIOC_QBUF takes a v4l2_buffer.
                unsafe { ioctl(fd, VIDIOC_QBUF, &mut buffer(older.index)) }?;
            }
        }
        let Some((ready, dequeued)) = newest else {
            return Ok(None);
        };
        let data = &self.mapped[ready.index as usize];
        let used = ready.bytesused as usize;
        let destination = destination();
        destination.clear();
        // DQBUF gives userspace ownership until QBUF returns the mapping to the driver.
        destination.extend_from_slice(unsafe { std::slice::from_raw_parts(data.ptr.cast(), used) });
        // SAFETY: VIDIOC_QBUF takes a v4l2_buffer.
        unsafe { ioctl(fd, VIDIOC_QBUF, &mut buffer(ready.index)) }?;
        let timestamp = Duration::new(
            ready.timestamp.tv_sec as u64,
            ready.timestamp.tv_usec as u32 * 1_000,
        );

        Ok(Some(Captured {
            timestamp,
            dequeued,
        }))
    }

    pub fn stop(self) -> io::Result<()> {
        let mut kind = Type::VideoCapture as u32;
        // SAFETY: VIDIOC_STREAMOFF takes a 32-bit buffer type.
        unsafe { ioctl(self.handle.fd(), VIDIOC_STREAMOFF, &mut kind) }
    }
}

fn interval_from_v4l(interval: Fraction) -> ModeInterval {
    ModeInterval {
        numerator: interval.numerator,
        denominator: interval.denominator,
    }
}

fn pixel_format(fourcc: FourCC) -> Option<PixelFormat> {
    match &fourcc.repr {
        b"MJPG" => Some(PixelFormat::Mjpeg),
        b"YUYV" => Some(PixelFormat::Yuyv),
        b"NV12" => Some(PixelFormat::Nv12),
        _ => None,
    }
}

fn fourcc(pixel: PixelFormat) -> FourCC {
    FourCC::new(match pixel {
        PixelFormat::Mjpeg => b"MJPG",
        PixelFormat::Yuyv => b"YUYV",
        PixelFormat::Nv12 => b"NV12",
    })
}

fn color(format: v4l2_pix_format, pixel: PixelFormat) -> Color {
    // YUV capture formats use the YCbCr member of the union.
    let encoding = unsafe { format.__bindgen_anon_1.ycbcr_enc };
    // The default encoding is BT.601 for every colorspace uvcvideo reports
    // except SMPTE 240M.
    let (kr, kb) = match (encoding, format.colorspace) {
        (V4L2_YCBCR_ENC_709, _) => (0.2126, 0.0722),
        (V4L2_YCBCR_ENC_SMPTE240M, _) | (V4L2_YCBCR_ENC_DEFAULT, V4L2_COLORSPACE_SMPTE240M) => {
            (0.2122, 0.0865)
        }
        _ => (0.299, 0.114),
    };
    Color {
        kr,
        kb,
        full_range: pixel == PixelFormat::Mjpeg,
    }
}

fn buffer(index: u32) -> v4l2_buffer {
    v4l2_buffer {
        index,
        type_: Type::VideoCapture as u32,
        memory: Memory::Mmap as u32,
        ..unsafe { std::mem::zeroed() }
    }
}

struct Mapping {
    ptr: *mut libc::c_void,
    len: usize,
}

impl Mapping {
    fn new(fd: RawFd, index: u32) -> io::Result<Self> {
        let mut query = buffer(index);
        // SAFETY: VIDIOC_QUERYBUF takes a v4l2_buffer.
        unsafe { ioctl(fd, VIDIOC_QUERYBUF, &mut query) }?;
        let len = query.length as usize;
        let ptr = unsafe {
            v4l2::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                query.m.offset.into(),
            )?
        };
        let mapping = Self { ptr, len };
        // SAFETY: VIDIOC_QBUF takes a v4l2_buffer.
        unsafe { ioctl(fd, VIDIOC_QBUF, &mut buffer(index)) }?;
        Ok(mapping)
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // Each successful mmap owns the mapping until this value drops.
        let _ = unsafe { v4l2::munmap(self.ptr, self.len) };
    }
}

// SAFETY: The request must accept a pointer to T and value must satisfy its requirements.
unsafe fn ioctl<T>(fd: RawFd, request: _IOC_TYPE, value: &mut T) -> io::Result<()> {
    unsafe { v4l2::ioctl(fd, request, std::ptr::from_mut(value).cast()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use v4l::v4l_sys::{
        v4l2_colorspace_V4L2_COLORSPACE_SMPTE170M as V4L2_COLORSPACE_SMPTE170M,
        v4l2_colorspace_V4L2_COLORSPACE_SRGB as V4L2_COLORSPACE_SRGB,
        v4l2_ycbcr_encoding_V4L2_YCBCR_ENC_601 as V4L2_YCBCR_ENC_601,
    };

    fn format(colorspace: u32, encoding: u32) -> v4l2_pix_format {
        let mut format = v4l2_pix_format {
            width: 1920,
            height: 1080,
            colorspace,
            ..unsafe { std::mem::zeroed() }
        };
        format.__bindgen_anon_1.ycbcr_enc = encoding;
        format
    }

    #[test]
    fn encoding_selects_the_matrix() {
        for (colorspace, encoding, kr, kb) in [
            (V4L2_COLORSPACE_SRGB, V4L2_YCBCR_ENC_709, 0.2126, 0.0722),
            (V4L2_COLORSPACE_SMPTE170M, V4L2_YCBCR_ENC_601, 0.299, 0.114),
            (V4L2_COLORSPACE_SRGB, V4L2_YCBCR_ENC_DEFAULT, 0.299, 0.114),
            (
                V4L2_COLORSPACE_SMPTE240M,
                V4L2_YCBCR_ENC_DEFAULT,
                0.2122,
                0.0865,
            ),
        ] {
            let color = color(format(colorspace, encoding), PixelFormat::Nv12);
            assert_eq!((color.kr, color.kb), (kr, kb));
        }
    }

    #[test]
    fn only_mjpeg_is_full_range() {
        let format = format(V4L2_COLORSPACE_SRGB, V4L2_YCBCR_ENC_DEFAULT);
        assert!(color(format, PixelFormat::Mjpeg).full_range);
        assert!(!color(format, PixelFormat::Yuyv).full_range);
    }
}
