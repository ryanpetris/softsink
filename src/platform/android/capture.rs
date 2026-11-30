use super::{usbfs, with_activity};
use crate::capture::{Captured, Mode, Source};
use crate::decode::{Color, Layout};
use crate::uvc::{Descriptors, Frames};
use jni::objects::{JIntArray, JObjectArray, JString};
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::fd::FromRawFd;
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
    let [fd, config] = with_activity(|env, activity| {
        let id = env.new_string(&source.id)?;
        let value = env
            .call_method(
                activity,
                jni::jni_str!("openVideo"),
                jni::jni_sig!("(Ljava/lang/String;)[I"),
                &[(&id).into()],
            )?
            .l()?;
        let mut opened = [-1, 0];
        if !value.is_null() {
            env.cast_local::<JIntArray>(value)?
                .get_region(env, 0, &mut opened)?;
        }
        Ok(opened)
    })?;
    if fd < 0 {
        return Err(io::Error::other("USB permission or device unavailable"));
    }
    // The Java method detaches ownership of the duplicate to this caller.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.rewind()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Device {
        file,
        descriptors: Descriptors::parse(&bytes, config as u8),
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
        let video = usbfs::VideoInterfaces::claim(
            file,
            descriptors.control_interface(interface),
            interface,
        )?;
        // Selecting the zero-bandwidth setting before negotiation resets the
        // streaming endpoints on the host and the device. Without it, some
        // devices fail the first bulk transfer after the app starts.
        usbfs::alternate(&video.file, interface, 0)?;
        let control = |selector, request, data: &mut [u8]| {
            if !active() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            usbfs::control(&video.file, interface, selector, request, data)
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
        let Some(queue) = usbfs::Queue::start(video, negotiated.ep, negotiated.payload, active)?
        else {
            return Ok(None);
        };
        let mode = negotiated.format.mode;
        Ok(Some(Stream {
            mode,
            raw_layout: negotiated.layout,
            color: negotiated.format.color(),
            queue,
            frames: Frames::new(mode.pixel, negotiated.frame_bytes),
        }))
    }
}

pub struct Stream {
    pub mode: Mode,
    pub color: Color,
    pub raw_layout: Option<Layout>,
    queue: usbfs::Queue,
    frames: Frames,
}

impl Stream {
    pub fn next<'a>(
        &mut self,
        timeout: Duration,
        destination: impl FnOnce() -> &'a mut Vec<u8>,
    ) -> io::Result<Option<Captured>> {
        self.frames.ready.clear();
        self.queue.read(timeout, &mut self.frames)?;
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
