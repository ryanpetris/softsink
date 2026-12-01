use std::error::Error;
use std::mem::size_of;
use std::ptr::from_mut;

use cpal::platform::DeviceInner;
use cpal::traits::HostTrait;
use cpal::{Device, Host, HostId};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_Interface_PropertyW, CM_LOCATE_DEVNODE_NORMAL,
    CM_Locate_DevNodeW, CR_SUCCESS, MAX_DEVICE_ID_LEN,
};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_ContainerId;
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_ContainerId, DEVPKEY_Device_InstanceId, DEVPROP_TYPE_GUID, DEVPROP_TYPE_STRING,
    DEVPROPTYPE,
};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::IMMDevice;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToGUID};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoInitializeEx, STGM_READ,
};
use windows::core::{GUID, HSTRING, PWSTR};

use crate::audio::ControlKind;
use crate::capture::Source;

/// The kind of control `InputLevel` provides.
pub const EXTERNAL_CONTROL: ControlKind = ControlKind::System;

type InputResult = Result<(Device, Host, Option<InputLevel>), Box<dyn Error>>;

/// The capture endpoint's recording level and mute, as Sound settings shows
/// them.
pub struct InputLevel(IAudioEndpointVolume);

impl InputLevel {
    fn of(device: &Device) -> Option<Self> {
        let DeviceInner::Wasapi(device) = device.as_inner();
        let endpoint = device.immdevice()?;
        unsafe { endpoint.Activate(CLSCTX_ALL, None) }
            .ok()
            .map(Self)
    }

    pub fn volume(&self) -> Option<f32> {
        unsafe { self.0.GetMasterVolumeLevelScalar() }.ok()
    }

    pub fn muted(&self) -> Option<bool> {
        unsafe { self.0.GetMute() }
            .ok()
            .map(|muted| muted.as_bool())
    }

    pub fn set_volume(&self, volume: f32) -> bool {
        unsafe { self.0.SetMasterVolumeLevelScalar(volume, std::ptr::null()) }.is_ok()
    }

    pub fn set_muted(&self, muted: bool) {
        let _ = unsafe { self.0.SetMute(muted, std::ptr::null()) };
    }
}

pub fn has_sound_card(source: &Source) -> bool {
    matching_input(source).is_some()
}

pub fn paired_input(source: &Source) -> Option<impl FnOnce() -> InputResult> {
    let (device, host) = matching_input(source)?;
    Some(move || {
        let level = InputLevel::of(&device);
        Ok((device, host, level))
    })
}

fn video_container(source: &Source) -> Option<GUID> {
    const COMPUTER_CONTAINER: GUID = GUID::from_u128(0x00000000_0000_0000_ffff_ffffffffffff);
    let mut instance = [0u16; MAX_DEVICE_ID_LEN as usize];
    let mut kind = DEVPROPTYPE::default();
    let mut instance_size = size_of_val(&instance) as u32;
    let mut node = 0;
    let mut container = GUID::zeroed();
    let mut size = size_of::<GUID>() as u32;
    unsafe {
        let status = CM_Get_Device_Interface_PropertyW(
            &HSTRING::from(source.id.as_str()),
            &DEVPKEY_Device_InstanceId,
            &mut kind,
            Some(instance.as_mut_ptr().cast()),
            &mut instance_size,
            0,
        );
        if status != CR_SUCCESS || kind != DEVPROP_TYPE_STRING {
            return None;
        }
        if CM_Locate_DevNodeW(
            &mut node,
            PWSTR(instance.as_mut_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        ) != CR_SUCCESS
        {
            return None;
        }
        let status = CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_ContainerId,
            &mut kind,
            Some(from_mut(&mut container).cast()),
            &mut size,
            0,
        );
        (status == CR_SUCCESS
            && kind == DEVPROP_TYPE_GUID
            && size as usize == size_of::<GUID>()
            && container != GUID::zeroed()
            && container != COMPUTER_CONTAINER)
            .then_some(container)
    }
}

fn endpoint_container(device: &IMMDevice) -> Option<GUID> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut value = store.GetValue(&PKEY_Device_ContainerId).ok()?;
        let container = PropVariantToGUID(&value).ok();
        let _ = PropVariantClear(&mut value);
        container
    }
}

fn matching_input(source: &Source) -> Option<(Device, Host)> {
    thread_local! {
        // WASAPI endpoints and streams keep using COM after this lookup returns.
        static COM: bool = {
            let status = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            status.is_ok() || status == RPC_E_CHANGED_MODE
        };
    }
    let container = video_container(source)?;
    if !COM.with(|initialized| *initialized) {
        return None;
    }
    let host = cpal::host_from_id(HostId::Wasapi).ok()?;
    let input = host.input_devices().ok()?.find(|input| {
        let DeviceInner::Wasapi(device) = input.as_inner();
        device
            .immdevice()
            .and_then(|endpoint| endpoint_container(&endpoint))
            == Some(container)
    })?;
    Some((input, host))
}
