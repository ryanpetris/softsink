use crate::capture::Source;
use cpal::traits::HostTrait;
use cpal::{Device, DeviceId, Host};
use std::error::Error;

type InputResult = Result<(Device, Host, Option<InputLevel>), Box<dyn Error>>;

/// The paired input's own recording level and mute, which this platform
/// does not control.
pub enum InputLevel {}

impl InputLevel {
    pub fn volume(&self) -> Option<f32> {
        match *self {}
    }

    pub fn muted(&self) -> Option<bool> {
        match *self {}
    }

    pub fn set_volume(&self, _: f32) {
        match *self {}
    }

    pub fn set_muted(&self, _: bool) {
        match *self {}
    }
}

fn audio_input(source: &Source) -> Option<DeviceId> {
    let id = super::with_activity(|env, activity| {
        let id = env.new_string(&source.id)?;
        env.call_method(
            activity,
            jni::jni_str!("audioInput"),
            jni::jni_sig!("(Ljava/lang/String;)I"),
            &[(&id).into()],
        )?
        .i()
    })
    .ok()?;
    (id >= 0).then(|| DeviceId::new(cpal::HostId::AAudio, id.to_string()))
}

pub fn has_sound_card(source: &Source) -> bool {
    audio_input(source).is_some()
}

pub fn paired_input(source: &Source) -> Option<impl FnOnce() -> InputResult> {
    let id = audio_input(source)?;
    Some(move || {
        let host = cpal::default_host();
        Ok((
            host.device_by_id(&id)
                .ok_or("USB audio input disconnected")?,
            host,
            None,
        ))
    })
}
