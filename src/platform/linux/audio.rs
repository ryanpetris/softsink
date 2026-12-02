use std::cell::{Cell, RefCell};
use std::error::Error;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, Host};
use pipewire as pw;
use pw::permissions::PermissionFlags;
use pw::spa::param::ParamType;
use pw::spa::pod::deserialize::PodDeserializer;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Pod, Property, Value, ValueArray};
use pw::spa::sys as spa_sys;
use pw::spa::utils::Id;
use pw::types::ObjectType;

use crate::audio::{Balance, ControlKind};
use crate::capture::Source;

/// The kind of control `InputLevel` provides.
pub const EXTERNAL_CONTROL: ControlKind = ControlKind::System;

type InputResult = Result<(Device, Host, Option<InputLevel>), Box<dyn Error>>;

fn usb_parent(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|parent| parent.join("idVendor").is_file())
}

fn usb_audio_parent(source: &Source) -> Option<PathBuf> {
    let node = Path::new(&source.id).file_name()?;
    let video = fs::canonicalize(Path::new("/sys/class/video4linux").join(node)).ok()?;
    let video = usb_parent(&video)?;
    fs::read_dir("/sys/class/sound")
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().as_encoded_bytes().starts_with(b"card"))
        .filter_map(|entry| fs::canonicalize(entry.path()).ok())
        .any(|card| usb_parent(&card) == Some(video))
        .then(|| video.to_owned())
}

pub fn has_sound_card(source: &Source) -> bool {
    usb_audio_parent(source).is_some()
}

/// Finds the sound card before the caller starts the PipeWire lookup.
pub fn paired_input(source: &Source) -> Option<impl FnOnce() -> InputResult> {
    let video = usb_audio_parent(source)?;
    Some(move || open_input(video))
}

/// A PipeWire input node on the capture card: its name, the device it
/// belongs to, and the device's route for it.
struct CardNode {
    name: String,
    device: Option<u32>,
    route_device: Option<i32>,
}

/// The card's input route and its volume and mute, the recording level
/// desktop sound settings show for it.
#[derive(Clone)]
struct Route {
    index: i32,
    device: i32,
    /// Each channel's linear volume.
    volumes: Option<Vec<f32>>,
    muted: Option<bool>,
}

impl Route {
    /// The level desktop sound settings show: the cube root of the loudest
    /// channel's linear volume.
    fn volume(&self) -> Option<f32> {
        let volumes = self.volumes.as_ref()?;
        let loudest = volumes.iter().copied().fold(0.0, f32::max);
        Some(loudest.cbrt().clamp(0.0, 1.0))
    }
}

/// The capture card's recording level and mute, as desktop sound settings
/// show them.
pub struct InputLevel {
    _listener: pw::device::DeviceListener,
    device: pw::device::Device,
    route: Rc<RefCell<Option<Route>>>,
    route_pending: Cell<bool>,
    balance: Balance,
    core: pw::core::CoreRc,
    _context: pw::context::ContextRc,
    mainloop: pw::main_loop::MainLoopRc,
}

impl InputLevel {
    /// Refreshes the input route and reports whether PipeWire returns it.
    fn update(&self) -> bool {
        // Drain a timed-out enumeration before its replies can fill the new cache.
        if self.route_pending.get() && round_trip(&self.mainloop, &self.core).is_err() {
            return false;
        }
        self.route.borrow_mut().take();
        self.device
            .enum_params(0, Some(ParamType::Route), 0, u32::MAX);
        let done = round_trip(&self.mainloop, &self.core).is_ok();
        self.route_pending.set(!done);
        done && self.route.borrow().is_some()
    }

    /// The level PipeWire last reported.
    pub fn volume(&self) -> Option<f32> {
        self.update()
            .then(|| self.route.borrow().as_ref().and_then(Route::volume))
            .flatten()
    }

    /// The mute PipeWire last reported.
    pub fn muted(&self) -> Option<bool> {
        self.update()
            .then(|| self.route.borrow().as_ref().and_then(|route| route.muted))
            .flatten()
    }

    pub fn set_volume(&self, volume: f32) -> bool {
        self.send(|route| {
            let volumes = route.volumes.as_deref()?;
            Some(Property::new(
                spa_sys::SPA_PROP_channelVolumes,
                Value::ValueArray(ValueArray::Float(
                    self.balance.scale(volumes, volume.powi(3)),
                )),
            ))
        })
    }

    pub fn set_muted(&self, muted: bool) {
        self.send(|route| {
            route.muted?;
            Some(Property::new(spa_sys::SPA_PROP_mute, Value::Bool(muted)))
        });
    }

    /// Sends one route property to PipeWire for the route as it stands now,
    /// so a port chosen elsewhere is kept. The value reads back once
    /// PipeWire applies it.
    fn send(&self, property: impl FnOnce(&Route) -> Option<Property>) -> bool {
        if !self.update() {
            return false;
        }
        let Some(route) = self.route.borrow().clone() else {
            return false;
        };
        let Some(property) = property(&route) else {
            return false;
        };
        let value = route_value(&route, property);
        let Ok((bytes, _)) = PodSerializer::serialize(Cursor::new(Vec::new()), &value) else {
            return false;
        };
        let bytes = bytes.into_inner();
        let Some(pod) = Pod::from_bytes(&bytes) else {
            return false;
        };
        self.device.set_param(ParamType::Route, 0, pod);
        self.update()
    }
}

/// A Route param that sets one property of `route` and asks the session
/// manager to keep it. Desktop sound settings show the cube root of the
/// linear channel volume.
fn route_value(route: &Route, property: Property) -> Value {
    let props = Value::Object(Object {
        type_: spa_sys::SPA_TYPE_OBJECT_Props,
        id: spa_sys::SPA_PARAM_Route,
        properties: vec![property],
    });
    Value::Object(Object {
        type_: spa_sys::SPA_TYPE_OBJECT_ParamRoute,
        id: spa_sys::SPA_PARAM_Route,
        properties: vec![
            Property::new(spa_sys::SPA_PARAM_ROUTE_index, Value::Int(route.index)),
            Property::new(spa_sys::SPA_PARAM_ROUTE_device, Value::Int(route.device)),
            Property::new(spa_sys::SPA_PARAM_ROUTE_props, props),
            Property::new(spa_sys::SPA_PARAM_ROUTE_save, Value::Bool(true)),
        ],
    })
}

/// Reads an input route for `device` from a Route param.
fn parse_route(value: &Value, device: i32) -> Option<Route> {
    let Value::Object(object) = value else {
        return None;
    };
    let property = |key| {
        object
            .properties
            .iter()
            .find(|property| property.key == key)
            .map(|property| &property.value)
    };
    let (
        Some(Value::Int(index)),
        Some(Value::Id(Id(direction))),
        Some(Value::Int(route_device)),
        Some(Value::Object(props)),
    ) = (
        property(spa_sys::SPA_PARAM_ROUTE_index),
        property(spa_sys::SPA_PARAM_ROUTE_direction),
        property(spa_sys::SPA_PARAM_ROUTE_device),
        property(spa_sys::SPA_PARAM_ROUTE_props),
    )
    else {
        return None;
    };
    if *direction != spa_sys::SPA_DIRECTION_INPUT || *route_device != device {
        return None;
    }
    let prop = |key| {
        props
            .properties
            .iter()
            .find(|property| property.key == key)
            .map(|property| &property.value)
    };
    let volumes = match prop(spa_sys::SPA_PROP_channelVolumes) {
        Some(Value::ValueArray(ValueArray::Float(volumes))) => Some(volumes),
        _ => None,
    };
    let muted = match prop(spa_sys::SPA_PROP_mute) {
        Some(Value::Bool(muted)) => Some(*muted),
        _ => None,
    };
    if volumes.is_none() && muted.is_none() {
        return None;
    }
    Some(Route {
        index: *index,
        device: *route_device,
        volumes: volumes.cloned(),
        muted,
    })
}

/// Waits until PipeWire has handled everything sent before.
fn round_trip(
    mainloop: &pw::main_loop::MainLoopRc,
    core: &pw::core::CoreRc,
) -> Result<(), Box<dyn Error>> {
    let pending = core.sync(0)?;
    let done = Rc::new(Cell::new(false));
    let _listener = core
        .add_listener_local()
        .done({
            let done = Rc::clone(&done);
            move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    done.set(true);
                }
            }
        })
        .register();
    while !done.get() {
        if mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_secs(1)))
            <= 0
        {
            return Err("PipeWire device lookup timed out".into());
        }
    }
    Ok(())
}

fn open_input(video: PathBuf) -> InputResult {
    let host = cpal::host_from_id(cpal::HostId::PipeWire)?;
    let nodes = Rc::new(RefCell::new(Vec::<CardNode>::new()));
    let devices = Rc::new(RefCell::new(Vec::<(u32, pw::device::Device)>::new()));
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    {
        let registry = core.get_registry_rc()?;
        let _registry_listener = registry
            .add_listener_local()
            .global({
                let registry = registry.clone();
                let bindings = RefCell::new(Vec::new());
                let nodes = Rc::clone(&nodes);
                let devices = Rc::clone(&devices);
                move |global| {
                    let audio = |classes: &[&str]| {
                        global.props.is_some_and(|props| {
                            props
                                .get("media.class")
                                .is_some_and(|class| classes.contains(&class))
                        })
                    };
                    // Setting a route needs write and execute permission.
                    let writable = global
                        .permissions
                        .contains(PermissionFlags::W | PermissionFlags::X);
                    if global.type_ == ObjectType::Device && audio(&["Audio/Device"]) && writable {
                        if let Ok(device) = registry.bind::<pw::device::Device, _>(global) {
                            devices.borrow_mut().push((global.id, device));
                        }
                        return;
                    }
                    if global.type_ != ObjectType::Node || !audio(&["Audio/Source", "Audio/Duplex"])
                    {
                        return;
                    }
                    let Ok(node) = registry.bind::<pw::node::Node, _>(global) else {
                        return;
                    };
                    let video = video.clone();
                    let nodes = Rc::clone(&nodes);
                    let listener = node
                        .add_listener_local()
                        .info(move |info| {
                            let Some(props) = info.props() else { return };
                            let Some(card) = props
                                .get("api.alsa.pcm.card")
                                .and_then(|card| card.parse::<u32>().ok())
                            else {
                                return;
                            };
                            let path =
                                fs::canonicalize(format!("/sys/class/sound/card{card}")).ok();
                            if path.as_deref().and_then(usb_parent) == Some(video.as_path())
                                && let Some(name) = props.get("node.name")
                            {
                                nodes.borrow_mut().push(CardNode {
                                    name: name.to_owned(),
                                    device: props.get("device.id").and_then(|id| id.parse().ok()),
                                    route_device: props
                                        .get("card.profile.device")
                                        .and_then(|device| device.parse().ok()),
                                });
                            }
                        })
                        .register();
                    bindings.borrow_mut().push((listener, node));
                }
            })
            .register();

        // The registry lists nodes first. Their ALSA properties arrive after binding.
        for _ in 0..2 {
            round_trip(&mainloop, &core)?;
        }
    }
    let input = host
        .input_devices()?
        .find(|device| {
            device
                .id()
                .is_ok_and(|id| nodes.borrow().iter().any(|node| id.id() == node.name))
        })
        .ok_or("No matching PipeWire audio input")?;
    let node = input.id().ok().and_then(|id| {
        let nodes = nodes.borrow();
        let node = nodes.iter().find(|node| id.id() == node.name)?;
        Some((node.device?, node.route_device?))
    });
    let level = match node {
        Some((device_id, route_device)) => {
            let mut devices = devices.borrow_mut();
            let device = devices
                .iter()
                .position(|(id, _)| *id == device_id)
                .map(|index| devices.swap_remove(index).1);
            match device {
                Some(device) => {
                    let route = Rc::new(RefCell::new(None));
                    let listener = device
                        .add_listener_local()
                        .param({
                            let route = Rc::clone(&route);
                            move |_, _, _, _, param| {
                                let found = param
                                    .and_then(|pod| {
                                        PodDeserializer::deserialize_any_from(pod.as_bytes()).ok()
                                    })
                                    .and_then(|(_, value)| parse_route(&value, route_device));
                                if found.is_some() {
                                    *route.borrow_mut() = found;
                                }
                            }
                        })
                        .register();
                    Some(InputLevel {
                        _listener: listener,
                        device,
                        route,
                        route_pending: Cell::new(false),
                        balance: Balance::default(),
                        core,
                        _context: context,
                        mainloop,
                    })
                }
                None => None,
            }
        }
        None => None,
    };
    Ok((input, host, level))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_param_round_trips_its_volume() {
        let route = Route {
            index: 3,
            device: 7,
            volumes: Some(vec![0.5, 0.25]),
            muted: Some(false),
        };
        let value = route_value(
            &route,
            Property::new(
                spa_sys::SPA_PROP_channelVolumes,
                Value::ValueArray(ValueArray::Float(crate::audio::rescale(
                    &[0.5, 0.25],
                    0.75f32.powi(3),
                ))),
            ),
        );
        let (bytes, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &value).unwrap();
        let bytes = bytes.into_inner();
        let pod = Pod::from_bytes(&bytes).unwrap();
        let (_, parsed) = PodDeserializer::deserialize_any_from(pod.as_bytes()).unwrap();
        // Set requests carry no direction, so add the one routes report.
        let Value::Object(mut object) = parsed else {
            panic!("not an object");
        };
        object.properties.push(Property::new(
            spa_sys::SPA_PARAM_ROUTE_direction,
            Value::Id(Id(spa_sys::SPA_DIRECTION_INPUT)),
        ));
        let parsed = parse_route(&Value::Object(object), 7).unwrap();
        assert_eq!((parsed.index, parsed.device), (3, 7));
        assert!((parsed.volume().unwrap() - 0.75).abs() < 1e-5);
        let volumes = parsed.volumes.unwrap();
        assert!((volumes[1] / volumes[0] - 0.5).abs() < 1e-5);
        assert_eq!(parsed.muted, None);
        assert!(parse_route(&value, 8).is_none());
    }
}
