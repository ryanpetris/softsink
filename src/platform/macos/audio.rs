use std::error::Error;

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, Host};
use objc2_av_foundation::AVMediaTypeAudio;
use objc2_core_foundation::{CFNumber, CFRetained, CFString, CFType};
use objc2_io_kit::{
    IOIteratorNext, IOObjectRelease, IORegistryEntryCreateCFProperty, IOServiceGetMatchingServices,
    IOServiceMatching, io_object_t, kIOMainPortDefault, kIOReturnSuccess,
};

use super::authorize;
use crate::capture::Source;

type InputResult = Result<(Device, Host), Box<dyn Error>>;

pub fn has_sound_card(source: &Source) -> bool {
    paired(source).is_some()
}

/// Finds the input before the caller asks for microphone access.
pub fn paired_input(source: &Source) -> Option<impl FnOnce() -> InputResult> {
    let pair = paired(source)?;
    Some(move || {
        authorize(unsafe { AVMediaTypeAudio }, "Microphone")?;
        Ok(pair)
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
