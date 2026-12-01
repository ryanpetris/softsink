use super::{open_usb, usbfs, with_activity};
use crate::capture::{Captured, Mode, Source};
use crate::decode::{Color, Layout};
use crate::uvc::{BulkPayload, Descriptors, Frames};
use jni::objects::{JObjectArray, JString};
use std::fs::File;
use std::io;
use std::sync::Arc;
use std::time::Duration;

pub fn devices() -> Vec<Source> {
    with_activity(|env, activity| {
        let value = env
            .call_method(
                activity,
                jni::jni_str!("videoDevices"),
                jni::jni_sig!("()[Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        let array = env.cast_local::<JObjectArray<JString>>(value)?;
        let mut devices = Vec::new();
        for i in (0..array.len(env)?).step_by(2) {
            let id = array.get_element(env, i)?;
            let name = array.get_element(env, i + 1)?;
            devices.push(Source {
                id: String::from(id.mutf8_chars(env)?),
                name: String::from(name.mutf8_chars(env)?),
            });
        }
        devices.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(devices)
    })
    .unwrap_or_default()
}

pub struct Device {
    file: File,
    descriptors: Descriptors,
}

pub fn open(source: &Source) -> io::Result<Device> {
    let (file, bytes, config) = open_usb(source, jni::jni_str!("openVideo"))?;
    Ok(Device {
        file,
        descriptors: Descriptors::parse(&bytes, config),
    })
}

impl Device {
    pub fn modes(&self) -> io::Result<Vec<Mode>> {
        let mut modes = Vec::new();
        for format in &self.descriptors.formats {
            if !modes.contains(&format.mode) {
                modes.push(format.mode);
            }
        }
        Ok(modes)
    }

    pub fn start(self, requested: Mode) -> io::Result<Option<Stream>> {
        let session = super::foreground_session();
        if session == 0 {
            return Ok(None);
        }
        let active = || super::foreground_session() == session;
        match self.start_active(requested, active) {
            Ok(Some(stream)) if !active() => {
                let _ = stream.stop();
                Ok(None)
            }
            Err(_) if !active() => Ok(None),
            result => result,
        }
    }

    fn start_active(
        self,
        requested: Mode,
        active: impl Fn() -> bool,
    ) -> io::Result<Option<Stream>> {
        let Device { file, descriptors } = self;
        let format = descriptors
            .formats
            .iter()
            .find(|f| f.mode == requested)
            .ok_or_else(|| io::Error::other("Unknown capture mode"))?;
        let interface = format.interface;
        let video =
            usbfs::Interfaces::claim(file, descriptors.control_interface(interface), interface)?;
        // Selecting the zero-bandwidth setting before negotiation resets the
        // streaming endpoints on the host and the device. Without it, some
        // devices fail the first bulk transfer after the app starts.
        usbfs::alternate(&video.file, interface, 0)?;
        let control = |selector: u8, request, data: &mut [u8]| {
            if !active() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            usbfs::control(
                &video.file,
                (request & 0x80) | 0x21,
                request,
                u16::from(selector) << 8,
                interface.into(),
                data,
            )
        };
        let mut len = [0; 2];
        let size = match control(1, 0x85, &mut len) {
            Ok(2) if matches!(u16::from_le_bytes(len), 26 | 34 | 48) => {
                usize::from(u16::from_le_bytes(len))
            }
            _ => descriptors.probe_length(interface),
        };
        let mut probe = vec![0; size];
        // Preserve device defaults for fields outside the requested format.
        let _ = control(1, 0x81, &mut probe);
        probe[..2].copy_from_slice(&1u16.to_le_bytes());
        probe[2] = format.format;
        probe[3] = format.frame;
        probe[4..8].copy_from_slice(&requested.interval.numerator.to_le_bytes());
        if control(1, 1, &mut probe)? != size || control(1, 0x81, &mut probe)? != size {
            return Err(io::Error::other("Short UVC probe response"));
        }
        let negotiated = descriptors.negotiate(*format, &mut probe)?;
        if control(2, 1, &mut probe)? != size {
            return Err(io::Error::other("Short UVC commit"));
        }
        if !active() {
            return Ok(None);
        }
        let ep = negotiated.ep;
        if !ep.bulk || ep.alt != 0 {
            usbfs::alternate(&video.file, ep.interface, ep.alt)?;
        }
        let queue = usbfs::Queue::start(
            Arc::new(video),
            ep,
            ep.queue_size(negotiated.payload),
            active,
        )?;
        let mode = negotiated.format.mode;
        Ok(Some(Stream {
            mode,
            raw_layout: negotiated.layout,
            color: negotiated.format.color(),
            queue,
            frames: Frames::new(mode.pixel, negotiated.frame_bytes),
            bulk: ep.bulk.then(|| BulkPayload::new(negotiated.payload)),
        }))
    }
}

pub struct Stream {
    pub mode: Mode,
    pub color: Color,
    pub raw_layout: Option<Layout>,
    queue: usbfs::Queue,
    frames: Frames,
    bulk: Option<BulkPayload>,
}

impl Stream {
    pub fn next<'a>(
        &mut self,
        timeout: Duration,
        destination: impl FnOnce() -> &'a mut Vec<u8>,
    ) -> io::Result<Option<Captured>> {
        self.frames.ready.clear();
        self.queue.read(timeout, |transfer| {
            let status = transfer.status();
            if status != 0 && (self.bulk.is_some() || status != -libc::EXDEV) {
                return Err(io::Error::from_raw_os_error(-status));
            }
            let now = super::monotonic_now();
            if let Some(bulk) = &mut self.bulk {
                if let Some((data, short)) = transfer.bulk() {
                    bulk.transfer(data, short, &mut self.frames, now);
                } else {
                    self.frames.lost_packet();
                }
            } else {
                for packet in transfer.packets() {
                    if let Some(data) = packet {
                        self.frames.packet(data, now);
                    } else {
                        self.frames.lost_packet();
                    }
                }
            }
            Ok(())
        })?;
        if self.frames.ready.is_empty() {
            return Ok(None);
        }
        let dequeued = super::monotonic_now();
        destination().clone_from(&self.frames.ready);
        Ok(Some(Captured {
            timestamp: self.frames.timestamp,
            dequeued,
        }))
    }

    pub fn stop(self) -> io::Result<()> {
        self.queue.stop()
    }
}
