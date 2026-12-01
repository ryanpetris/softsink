use std::error::Error;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{NonNull, null};

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, Host};
use objc2_av_foundation::AVMediaTypeAudio;
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectIsPropertySettable,
    AudioObjectPropertyAddress, AudioObjectPropertySelector, AudioObjectSetPropertyData,
    kAudioDevicePropertyMute, kAudioDevicePropertyVolumeScalar,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFNumber, CFRetained, CFString, CFType};
use objc2_io_kit::{
    IOIteratorNext, IOObjectRelease, IORegistryEntryCreateCFProperty, IOServiceGetMatchingServices,
    IOServiceMatching, io_object_t, kIOMainPortDefault, kIOReturnSuccess,
};

use super::authorize;
use crate::audio::{Balance, ControlKind};
use crate::capture::Source;

/// The kind of control `InputLevel` provides.
pub const EXTERNAL_CONTROL: ControlKind = ControlKind::System;

type InputResult = Result<(Device, Host, Option<InputLevel>), Box<dyn Error>>;

/// The input volume and mute of the capture card's Core Audio device, each
/// where the card has it.
pub struct InputLevel {
    device: AudioObjectID,
    /// The elements with an input volume: the main element, or each channel.
    volumes: Vec<u32>,
    balance: Balance,
    mute: bool,
}

fn input(selector: AudioObjectPropertySelector, element: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeInput,
        mElement: element,
    }
}

impl InputLevel {
    fn of(device: &Device) -> Option<Self> {
        let uid = CFString::from_str(device.id().ok()?.id());
        let uid: *const CFString = &*uid;
        let translate = AudioObjectPropertyAddress {
            mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };
        let mut id: AudioObjectID = 0;
        let mut size = size_of::<AudioObjectID>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                kAudioObjectSystemObject as AudioObjectID,
                NonNull::from(&translate),
                size_of::<*const CFString>() as u32,
                (&raw const uid).cast(),
                NonNull::from(&mut size),
                NonNull::from(&mut id).cast(),
            )
        };
        if status != 0 || id == 0 {
            return None;
        }
        let settable = |selector, element| {
            let mut settable = 0;
            let status = unsafe {
                AudioObjectIsPropertySettable(
                    id,
                    NonNull::from(&input(selector, element)),
                    NonNull::from(&mut settable),
                )
            };
            status == 0 && settable != 0
        };
        let main = kAudioObjectPropertyElementMain;
        let volumes = if settable(kAudioDevicePropertyVolumeScalar, main) {
            vec![main]
        } else {
            (1..=2)
                .filter(|&channel| settable(kAudioDevicePropertyVolumeScalar, channel))
                .collect()
        };
        let mute = settable(kAudioDevicePropertyMute, main);
        (!volumes.is_empty() || mute).then_some(Self {
            device: id,
            volumes,
            balance: Balance::default(),
            mute,
        })
    }

    fn read<T: Default>(&self, selector: AudioObjectPropertySelector, element: u32) -> Option<T> {
        let mut value = T::default();
        let mut size = size_of::<T>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                self.device,
                NonNull::from(&input(selector, element)),
                0,
                null(),
                NonNull::from(&mut size),
                NonNull::from(&mut value).cast(),
            )
        };
        (status == 0).then_some(value)
    }

    fn write<T>(&self, selector: AudioObjectPropertySelector, element: u32, value: T) -> bool {
        let status = unsafe {
            AudioObjectSetPropertyData(
                self.device,
                NonNull::from(&input(selector, element)),
                0,
                null(),
                size_of::<T>() as u32,
                NonNull::from(&value).cast::<c_void>(),
            )
        };
        status == 0
    }

    /// The loudest channel's level, while every channel can be read, as
    /// `set_volume` needs them all.
    pub fn volume(&self) -> Option<f32> {
        self.volumes
            .iter()
            .map(|&element| self.read::<f32>(kAudioDevicePropertyVolumeScalar, element))
            .collect::<Option<Vec<f32>>>()?
            .into_iter()
            .reduce(f32::max)
    }

    pub fn muted(&self) -> Option<bool> {
        if !self.mute {
            return None;
        }
        self.read::<u32>(kAudioDevicePropertyMute, kAudioObjectPropertyElementMain)
            .map(|muted| muted != 0)
    }

    /// Sets the loudest channel to `volume`, scaling the others with it so
    /// their balance stays.
    pub fn set_volume(&self, volume: f32) -> bool {
        // A channel that cannot be read leaves the balance unknown.
        let Some(current) = self
            .volumes
            .iter()
            .map(|&element| self.read::<f32>(kAudioDevicePropertyVolumeScalar, element))
            .collect::<Option<Vec<f32>>>()
        else {
            return false;
        };
        let mut applied = !current.is_empty();
        for (&element, level) in self
            .volumes
            .iter()
            .zip(self.balance.scale(&current, volume))
        {
            applied &= self.write(kAudioDevicePropertyVolumeScalar, element, level);
        }
        applied
    }

    pub fn set_muted(&self, muted: bool) {
        if self.mute {
            self.write(
                kAudioDevicePropertyMute,
                kAudioObjectPropertyElementMain,
                u32::from(muted),
            );
        }
    }
}

pub fn has_sound_card(source: &Source) -> bool {
    paired(source).is_some()
}

/// Finds the input before the caller asks for microphone access.
pub fn paired_input(source: &Source) -> Option<impl FnOnce() -> InputResult> {
    let pair = paired(source)?;
    Some(move || {
        authorize(unsafe { AVMediaTypeAudio }, "Microphone")?;
        let (device, host) = pair;
        let level = InputLevel::of(&device);
        Ok((device, host, level))
    })
}

/// The one Core Audio input on the camera's USB device, and its host.
fn paired(source: &Source) -> Option<(Device, Host)> {
    let usb = UsbDevice::find(location(source)?)?;
    let host = cpal::host_from_id(cpal::HostId::CoreAudio).ok()?;
    // cpal reports a Core Audio device's UID as its ID.
    let mut inputs = host
        .input_devices()
        .ok()?
        .filter(|device| device.id().is_ok_and(|id| usb.owns(id.id())));
    let input = inputs.next()?;
    // A second match leaves no way to tell which input is the camera's.
    inputs.next().is_none().then_some((input, host))
}

/// The USB location ID of a UVC camera. AVFoundation names such a camera
/// `0x` followed by its location ID, vendor ID, and product ID as one
/// hexadecimal number.
fn location(source: &Source) -> Option<u32> {
    let id = u64::from_str_radix(source.id.strip_prefix("0x")?, 16).ok()?;
    Some((id >> 32) as u32)
}

/// What Apple's USB audio driver puts in the UIDs of the audio devices it
/// publishes for a USB device.
struct UsbDevice {
    manufacturer: String,
    product: String,
    serial: Option<String>,
    location: u32,
}

impl UsbDevice {
    /// Reads the strings of the USB device at `location` from the same
    /// registry properties the driver reads.
    fn find(location: u32) -> Option<Self> {
        let devices = Object::matching(c"IOUSBHostDevice")?;
        while let Some(device) = devices.next() {
            if device
                .property::<CFNumber>("locationID")
                .and_then(|id| id.as_i64())
                // IOKit stores the 32-bit ID as a signed number.
                .map(|id| id as u32)
                == Some(location)
            {
                let string = |key| {
                    device
                        .property::<CFString>(key)
                        .map(|value| value.to_string())
                        .filter(|value| !value.is_empty())
                };
                return Some(Self {
                    manufacturer: string("USB Vendor Name")
                        .unwrap_or_else(|| "Unknown Manufacturer".to_owned()),
                    product: string("USB Product Name")
                        .unwrap_or_else(|| "Unknown USB Audio Device".to_owned()),
                    serial: string("USB Serial Number"),
                    location,
                });
            }
        }
        None
    }

    /// Whether the driver published the audio device with this UID for this
    /// USB device. Its UIDs read
    /// `AppleUSBAudioEngine:<manufacturer>:<product>:<serial>:<interfaces>`,
    /// where `<serial>` is the device's serial number, or its location ID in
    /// lowercase hexadecimal when it has none.
    fn owns(&self, uid: &str) -> bool {
        let serial = self
            .serial
            .clone()
            .unwrap_or_else(|| format!("{:x}", self.location));
        let prefix = format!(
            "AppleUSBAudioEngine:{}:{}:{serial}:",
            self.manufacturer, self.product
        );
        uid.strip_prefix(&prefix)
            .is_some_and(|interfaces| !interfaces.contains(':'))
    }
}

/// An IOKit object, released on drop.
struct Object(io_object_t);

impl Object {
    fn matching(class: &std::ffi::CStr) -> Option<Self> {
        let matching = unsafe { IOServiceMatching(class.as_ptr()) }?;
        let mut services = 0;
        // The call consumes the matching dictionary.
        let result = unsafe {
            IOServiceGetMatchingServices(
                kIOMainPortDefault,
                Some(CFRetained::cast_unchecked(matching)),
                &mut services,
            )
        };
        (result == kIOReturnSuccess).then_some(Self(services))
    }

    /// The iterator's next object.
    fn next(&self) -> Option<Self> {
        Some(IOIteratorNext(self.0))
            .filter(|&object| object != 0)
            .map(Self)
    }

    fn property<T: objc2_core_foundation::ConcreteType>(
        &self,
        key: &'static str,
    ) -> Option<CFRetained<T>> {
        let key = CFString::from_static_str(key);
        unsafe { IORegistryEntryCreateCFProperty(self.0, Some(&key), None, 0) }
            .and_then(|value: CFRetained<CFType>| value.downcast().ok())
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        IOObjectRelease(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_is_the_high_half_of_a_uvc_unique_id() {
        let source = |id: &str| Source {
            id: id.to_owned(),
            name: String::new(),
        };
        assert_eq!(location(&source("0x14200000046d0825")), Some(0x1420_0000));
        assert_eq!(location(&source("0x100000046d0825")), Some(0x0010_0000));
        assert_eq!(
            location(&source("8A2C1F3E-0000-4000-8000-000000000000")),
            None
        );
    }

    #[test]
    fn usb_audio_uids_name_the_device_and_its_serial_number_or_location() {
        let with_serial = UsbDevice {
            manufacturer: "Maker".to_owned(),
            product: "Capture: HD".to_owned(),
            serial: Some("A1B2C3".to_owned()),
            location: 0x1420_0000,
        };
        assert!(with_serial.owns("AppleUSBAudioEngine:Maker:Capture: HD:A1B2C3:3,4"));
        assert!(!with_serial.owns("AppleUSBAudioEngine:Maker:Capture: HD:D4E5F6:3,4"));
        assert!(!with_serial.owns("AppleUSBAudioEngine:Other:Capture: HD:A1B2C3:3,4"));
        assert!(!with_serial.owns("AppleUSBAudioEngine:Maker:Capture: HD:14200000:3,4"));

        let without_serial = UsbDevice {
            manufacturer: "Unknown Manufacturer".to_owned(),
            product: "Capture".to_owned(),
            serial: None,
            location: 0x1420_0000,
        };
        assert!(without_serial.owns("AppleUSBAudioEngine:Unknown Manufacturer:Capture:14200000:2"));
        assert!(
            without_serial.owns("AppleUSBAudioEngine:Unknown Manufacturer:Capture:14200000:1,2")
        );
        assert!(
            !without_serial.owns("AppleUSBAudioEngine:Unknown Manufacturer:Capture:14100000:2")
        );
        assert!(!without_serial.owns("AppleUSBAudioEngine:Maker:Microphone:14200000:2"));
        assert!(!without_serial.owns("OtherDriver:Unknown Manufacturer:Capture:14200000:2"));
        assert!(!without_serial.owns("BuiltInMicrophoneDevice"));
    }
}
