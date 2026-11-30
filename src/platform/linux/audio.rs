use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, Host};

use crate::capture::Source;

type InputResult = Result<(Device, Host), Box<dyn Error>>;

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

fn open_input(video: PathBuf) -> InputResult {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use pipewire as pw;
    use pw::types::ObjectType;

    let host = cpal::host_from_id(cpal::HostId::PipeWire)?;
    let names = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        let registry = core.get_registry_rc()?;
        let _registry_listener = registry
            .add_listener_local()
            .global({
                let registry = registry.clone();
                let bindings = RefCell::new(Vec::new());
                let names = Rc::clone(&names);
                move |global| {
                    if global.type_ != ObjectType::Node
                        || !global.props.is_some_and(|props| {
                            matches!(
                                props.get("media.class"),
                                Some("Audio/Source" | "Audio/Duplex")
                            )
                        })
                    {
                        return;
                    }
                    let Ok(node) = registry.bind::<pw::node::Node, _>(global) else {
                        return;
                    };
                    let video = video.clone();
                    let names = Rc::clone(&names);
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
                                names.borrow_mut().push(name.to_owned());
                            }
                        })
                        .register();
                    bindings.borrow_mut().push((listener, node));
                }
            })
            .register();

        // The registry lists nodes first. Their ALSA properties arrive after binding.
        for _ in 0..2 {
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
        }
    }
    let input = host.input_devices()?.find(|device| {
        device
            .id()
            .is_ok_and(|id| names.borrow().iter().any(|name| id.id() == name))
    });
    Ok((input.ok_or("No matching PipeWire audio input")?, host))
}
