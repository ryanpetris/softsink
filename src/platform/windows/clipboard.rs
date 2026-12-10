use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

use winit::event_loop::{EventLoopProxy, OwnedDisplayHandle};

use crate::capture::Event;
use crate::render::Snapshot;

pub struct Clipboard {
    jobs: Sender<Snapshot>,
    stopping: Arc<AtomicBool>,
}

impl Clipboard {
    pub fn start(
        _: OwnedDisplayHandle,
        proxy: EventLoopProxy<Event>,
    ) -> Result<(Self, JoinHandle<()>), Box<dyn Error>> {
        let mut clipboard = arboard::Clipboard::new()?;
        let (jobs, requests) = mpsc::channel::<Snapshot>();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let worker = thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || {
                for snapshot in requests {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let (width, height) = (snapshot.width as usize, snapshot.height as usize);
                    let bytes = match snapshot.read_rgba(&stop) {
                        Ok(bytes) => bytes,
                        Err(_) if stop.load(Ordering::Relaxed) => break,
                        Err(error) => {
                            eprintln!("Cannot copy the frame: {error}");
                            continue;
                        }
                    };
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Err(error) = clipboard.set_image(arboard::ImageData {
                        width,
                        height,
                        bytes: bytes.into(),
                    }) {
                        eprintln!("Cannot copy the frame: {error}");
                    } else if proxy.send_event(Event::ClipboardCopied).is_err() {
                        break;
                    }
                }
            })?;
        Ok((Self { jobs, stopping }, worker))
    }

    pub fn copy(&self, snapshot: Snapshot) {
        if self.jobs.send(snapshot).is_err() {
            eprintln!("Cannot copy the frame: clipboard worker is unavailable");
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
    }
}
