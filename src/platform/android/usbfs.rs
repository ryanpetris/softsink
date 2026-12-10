use crate::uac::{Driver, DriverRestore};
use crate::uvc::{Endpoint, MAX_ISO_PACKETS, QueueSize};
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const USB: u32 = b'U' as u32;

#[repr(C)]
struct Control {
    kind: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32,
    data: *mut u8,
}

#[repr(C)]
#[derive(Default)]
struct Urb {
    kind: u8,
    endpoint: u8,
    status: i32,
    flags: u32,
    buffer: *mut u8,
    length: i32,
    actual: i32,
    start_frame: i32,
    packets: i32,
    errors: i32,
    signal: u32,
    context: *mut c_void,
}

#[derive(Default, Clone, Copy)]
#[repr(C)]
struct Packet {
    length: u32,
    actual: u32,
    status: i32,
}

#[repr(C)]
#[derive(Default)]
struct Request {
    urb: Urb,
    packets: [Packet; MAX_ISO_PACKETS],
}

struct Transfer {
    submitted: u64,
    request: Box<Request>,
    bytes: Vec<u8>,
}

fn result(n: i32) -> io::Result<usize> {
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

pub fn control(
    file: &File,
    kind: u8,
    request: u8,
    value: u16,
    index: u16,
    data: &mut [u8],
) -> io::Result<usize> {
    let length = u16::try_from(data.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "USB control transfer is too large",
        )
    })?;
    let mut ctl = Control {
        kind,
        request,
        value,
        index,
        length,
        timeout: 1000,
        data: data.as_mut_ptr(),
    };
    result(unsafe { libc::ioctl(file.as_raw_fd(), libc::_IOWR::<Control>(USB, 0), &mut ctl) })
}

pub fn microframes(file: &File) -> io::Result<bool> {
    // USBDEVFS_GET_SPEED returns USB_SPEED_HIGH (3) or a later speed for microframes.
    result(unsafe { libc::ioctl(file.as_raw_fd(), libc::_IO(USB, 31)) })
        .map(|speed| speed == 3 || speed >= 5)
}

pub fn alternate(file: &File, interface: u8, alt: u8) -> io::Result<()> {
    let setting = [u32::from(interface), u32::from(alt)];
    result(unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            libc::_IOR::<[u32; 2]>(USB, 4),
            setting.as_ptr(),
        )
    })?;
    Ok(())
}

#[repr(C)]
struct DriverIoctl {
    interface: i32,
    request: i32,
    data: *mut c_void,
}

fn driver_ioctl(file: &File, interface: u8, request: i32) -> io::Result<()> {
    let ctl = DriverIoctl {
        interface: interface.into(),
        request,
        data: ptr::null_mut(),
    };
    result(unsafe { libc::ioctl(file.as_raw_fd(), libc::_IOWR::<DriverIoctl>(USB, 18), &ctl) })?;
    Ok(())
}

fn interface_ioctl(file: &File, request: i32, id: u8) -> io::Result<()> {
    result(unsafe { libc::ioctl(file.as_raw_fd(), request, &u32::from(id)) })?;
    Ok(())
}

fn claim_audio_driver(file: &File, id: u8) -> io::Result<()> {
    #[repr(C)]
    struct DisconnectClaim {
        interface: u32,
        flags: u32,
        driver: [u8; 256],
    }
    let mut request = DisconnectClaim {
        interface: id.into(),
        flags: 1, // USBDEVFS_DISCONNECT_CLAIM_IF_DRIVER
        driver: [0; 256],
    };
    let name = b"snd-usb-audio";
    request.driver[..name.len()].copy_from_slice(name);
    result(unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            libc::_IOR::<DisconnectClaim>(USB, 27),
            &request,
        )
    })?;
    Ok(())
}

fn interface_driver(file: &File, interface: u8) -> Driver {
    #[repr(C)]
    struct GetDriver {
        interface: u32,
        name: [u8; 256],
    }
    let mut driver = GetDriver {
        interface: interface.into(),
        name: [0; 256],
    };
    match result(unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            libc::_IOW::<GetDriver>(USB, 8),
            &mut driver,
        )
    }) {
        Ok(_) if driver.name.starts_with(b"snd-usb-audio\0") => Driver::Audio,
        Err(e) if e.raw_os_error() == Some(libc::ENODATA) => Driver::Unbound,
        Ok(_) => Driver::Other,
        Err(_) => Driver::Unknown,
    }
}

#[derive(Default)]
struct Claims {
    claimed: Vec<u8>,
    restore: DriverRestore,
}

pub struct Interfaces {
    pub file: File,
    claims: Mutex<Claims>,
    audio: bool,
}

impl Interfaces {
    fn new(file: File) -> Self {
        Self {
            file,
            claims: Mutex::default(),
            audio: false,
        }
    }

    pub fn claim(file: File, control: Option<u8>, stream: u8) -> io::Result<Self> {
        let interfaces = Self::new(file);
        for id in control
            .filter(|id| *id != stream)
            .into_iter()
            .chain([stream])
        {
            interfaces.claim_interface(id, None, true)?;
        }
        Ok(interfaces)
    }

    pub fn audio(file: File) -> Self {
        let mut interfaces = Self::new(file);
        interfaces.audio = true;
        interfaces
    }

    pub fn claim_stream(
        &self,
        stream: u8,
        function: &crate::uac::Function,
        allow_detach: bool,
    ) -> io::Result<()> {
        let mut claims = self.claims.lock().unwrap();
        if let Some(index) = claims
            .claimed
            .iter()
            .position(|&id| id != function.control.interface && id != stream)
        {
            interface_ioctl(
                &self.file,
                libc::_IOR::<u32>(USB, 16),
                claims.claimed[index],
            )?;
            claims.claimed.remove(index);
        }
        drop(claims);
        self.claim_interface(stream, Some(function), allow_detach)
    }

    pub fn claim_interface(
        &self,
        id: u8,
        function: Option<&crate::uac::Function>,
        allow_detach: bool,
    ) -> io::Result<()> {
        let mut claims = self.claims.lock().unwrap();
        if claims.claimed.contains(&id) {
            return Ok(());
        }
        // Cloned file descriptors share usbfs claims. A comparison must also
        // leave interfaces already claimed by the working input alone.
        if !allow_detach && interface_driver(&self.file, id) != Driver::Unbound {
            return Err(io::Error::from_raw_os_error(libc::EBUSY));
        }
        let claim = || interface_ioctl(&self.file, libc::_IOR::<u32>(USB, 15), id);
        if let Err(e) = claim() {
            if !allow_detach || e.raw_os_error() != Some(libc::EBUSY) {
                return Err(e);
            }
            if let Some(function) = function {
                claims.restore.detach(
                    function,
                    id,
                    |n| interface_driver(&self.file, n),
                    |n| claim_audio_driver(&self.file, n),
                )?;
            } else {
                driver_ioctl(&self.file, id, libc::_IO(USB, 22))?;
                if let Err(e) = claim() {
                    let _ = driver_ioctl(&self.file, id, libc::_IO(USB, 23));
                    return Err(e);
                }
            }
        }
        claims.claimed.push(id);
        Ok(())
    }
}

impl Drop for Interfaces {
    fn drop(&mut self) {
        let claims = self.claims.get_mut().unwrap();
        for &id in claims.claimed.iter().rev() {
            let released = interface_ioctl(&self.file, libc::_IOR::<u32>(USB, 16), id);
            if !self.audio && released.is_ok() {
                let _ = driver_ioctl(&self.file, id, libc::_IO(USB, 23));
            }
        }
        claims.restore.release_siblings(
            |n| interface_driver(&self.file, n),
            |n| {
                claim_audio_driver(&self.file, n)?;
                interface_ioctl(&self.file, libc::_IOR::<u32>(USB, 16), n)
            },
        );
        for &(_, id) in &claims.restore.reconnect {
            if interface_driver(&self.file, id) == Driver::Unbound {
                let _ = driver_ioctl(&self.file, id, libc::_IO(USB, 23));
            }
        }
    }
}

pub struct Queue {
    interfaces: Arc<Interfaces>,
    transfers: Vec<Transfer>,
    ep: Endpoint,
}

pub struct Completion<'a> {
    transfer: &'a Transfer,
    capacity: usize,
}

impl Completion<'_> {
    pub fn submitted(&self) -> u64 {
        self.transfer.submitted
    }

    pub fn status(&self) -> i32 {
        self.transfer.request.urb.status
    }

    pub fn bulk(&self) -> Option<(&[u8], bool)> {
        let bytes = &self.transfer.bytes;
        let data = bytes.get(..self.transfer.request.urb.actual as usize)?;
        Some((data, data.len() < bytes.len()))
    }

    pub fn packets(&self) -> impl Iterator<Item = Option<&[u8]>> {
        self.transfer
            .request
            .packets
            .iter()
            .zip(self.transfer.bytes.chunks_exact(self.capacity))
            .map(|(descriptor, slot)| {
                if descriptor.status == 0 {
                    slot.get(..descriptor.actual as usize)
                } else {
                    None
                }
            })
    }
}

impl Queue {
    pub fn start(
        interfaces: Arc<Interfaces>,
        ep: Endpoint,
        size: QueueSize,
        active: impl Fn() -> bool,
    ) -> io::Result<Self> {
        let mut queue = Self {
            interfaces,
            transfers: Vec::new(),
            ep,
        };
        if let Err(e) = queue.fill(size, active) {
            let _ = queue.stop();
            return Err(e);
        }
        Ok(queue)
    }

    fn fill(&mut self, size: QueueSize, active: impl Fn() -> bool) -> io::Result<()> {
        let ep = self.ep;
        let result = size.fill(|length| {
            if !active() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let mut bytes = vec![0; length];
            let mut request = Box::<Request>::default();
            request.urb = Urb {
                kind: if ep.bulk { 3 } else { 0 },
                endpoint: ep.address,
                flags: if ep.bulk { 0 } else { 2 },
                buffer: bytes.as_mut_ptr(),
                length: length as i32,
                ..Default::default()
            };
            if !ep.bulk {
                request.urb.packets = (length / ep.capacity) as i32;
                request.packets.fill(Packet {
                    length: ep.capacity as u32,
                    ..Default::default()
                });
            }
            let mut transfer = Transfer {
                request,
                bytes,
                submitted: 0,
            };
            Self::submit(&self.interfaces.file, &mut transfer)?;
            let submitted = transfer.bytes.len();
            self.transfers.push(transfer);
            Ok(submitted)
        });
        match result {
            Err(e) if e.raw_os_error() == Some(libc::ENOMEM) && !self.transfers.is_empty() => {
                Ok(())
            }
            result => result,
        }
    }

    fn submit(file: &File, transfer: &mut Transfer) -> io::Result<()> {
        loop {
            transfer.submitted = super::monotonic_now().as_nanos() as u64;
            let submitted = result(unsafe {
                libc::ioctl(
                    file.as_raw_fd(),
                    libc::_IOR::<Urb>(USB, 10),
                    // Isochronous submissions include the trailing packet descriptors.
                    ptr::from_mut(transfer.request.as_mut()),
                )
            });
            match submitted {
                Ok(_) => return Ok(()),
                Err(e)
                    if e.raw_os_error() == Some(libc::ENOMEM)
                        && transfer.request.urb.packets > 1 =>
                {
                    // usbfs needs contiguous memory for each isochronous submission.
                    let urb = &mut transfer.request.urb;
                    urb.packets /= 2;
                    urb.length = urb.packets * transfer.request.packets[0].length as i32;
                    transfer.bytes = vec![0; urb.length as usize];
                    urb.buffer = transfer.bytes.as_mut_ptr();
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub fn read(
        &mut self,
        timeout: Duration,
        mut complete: impl FnMut(Completion<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut poll = libc::pollfd {
            fd: self.interfaces.file.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        match result(unsafe {
            libc::poll(
                &mut poll,
                1,
                timeout.as_millis().min(i32::MAX as u128) as i32,
            )
        }) {
            Ok(0) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(()),
            result => result?,
        };
        if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(io::Error::other("USB device disconnected"));
        }
        // Take at most the queued depth, so a fast camera cannot starve commands.
        for _ in 0..self.transfers.len() {
            let mut done: *mut Urb = ptr::null_mut();
            match result(unsafe {
                libc::ioctl(
                    self.interfaces.file.as_raw_fd(),
                    libc::_IOW::<*mut Urb>(USB, 13),
                    &mut done,
                )
            }) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    break;
                }
                result => result?,
            };
            let index = self
                .transfers
                .iter()
                .position(|t| ptr::eq(&t.request.urb, done))
                .ok_or_else(|| io::Error::other("Unknown USB request"))?;
            let transfer = &mut self.transfers[index];
            complete(Completion {
                transfer,
                capacity: self.ep.capacity,
            })?;
            let length = transfer.bytes.len();
            if let Err(e) = Self::submit(&self.interfaces.file, transfer) {
                if e.raw_os_error() == Some(libc::ENOMEM) && self.transfers.len() > 1 {
                    self.transfers.swap_remove(index);
                    continue;
                }
                return Err(e);
            }
            let submitted = transfer.bytes.len();
            if submitted < length {
                self.fill(
                    QueueSize {
                        transfer_bytes: submitted,
                        total_bytes: length - submitted,
                    },
                    || true,
                )?;
            }
        }
        Ok(())
    }

    pub fn stop(self) -> io::Result<()> {
        let file = &self.interfaces.file;
        if !self.ep.bulk {
            // Audio reuses this file across retries, even if the alternate reset fails.
            let cancelled = if self.interfaces.audio {
                self.discard()
            } else {
                Ok(())
            };
            let reset = alternate(file, self.ep.interface, 0);
            return reset.and(cancelled).and(self.drain());
        }
        self.discard()?;
        self.drain()?;
        let endpoint = u32::from(self.ep.address);
        result(unsafe { libc::ioctl(file.as_raw_fd(), libc::_IOR::<u32>(USB, 21), &endpoint) })?;
        Ok(())
    }

    fn discard(&self) -> io::Result<()> {
        let file = &self.interfaces.file;
        for transfer in &self.transfers {
            let discarded = result(unsafe {
                libc::ioctl(
                    file.as_raw_fd(),
                    libc::_IO(USB, 11),
                    ptr::from_ref(&transfer.request.urb),
                )
            });
            // usbfs returns EINVAL for requests that have already completed.
            if let Err(e) = discarded
                && e.raw_os_error() != Some(libc::EINVAL)
            {
                return Err(e);
            }
        }
        Ok(())
    }

    fn drain(&self) -> io::Result<()> {
        let file = &self.interfaces.file;
        loop {
            let mut done: *mut Urb = ptr::null_mut();
            match result(unsafe {
                libc::ioctl(file.as_raw_fd(), libc::_IOW::<*mut Urb>(USB, 13), &mut done)
            }) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
}
