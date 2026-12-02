use std::error::Error;
use std::io;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audioadapter_buffers::direct::InterleavedSlice;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, ErrorKind, Host, Stream, StreamConfig, SupportedBufferSize};
use rtrb::RingBuffer;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler, Resizable, SincInterpolationParameters,
    WindowFunction,
};

use crate::capture::Source;
#[cfg(target_os = "android")]
use crate::platform::audio::{Input as CaptureInput, Stream as CaptureStream};
use crate::platform::audio::{InputLevel, has_sound_card, paired_input};

#[cfg(not(target_os = "android"))]
type CaptureInput = cpal::Device;
#[cfg(not(target_os = "android"))]
type CaptureStream = Stream;
type Streams = (CaptureStream, Stream);

const BUFFER_FRAMES: usize = 256;
// A larger cushion tolerates more scheduling jitter at the cost of audio latency.
const CUSHION_MS: usize = 10;
pub(crate) const MAX_DRIFT: f64 = 0.005;
// Long enough for an output that has to wake up, such as a suspended
// Bluetooth sink, before a start counts as failed.
const START_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(any(target_os = "windows", test))]
const BACKEND_ERROR_TIMEOUT: Duration = Duration::from_secs(1);

// No capture timestamp reaches this value while playback is muted on connect.
const HELD: u64 = u64::MAX;

#[derive(Default)]
struct Session {
    audible_from: AtomicU64,
    sound_card: AtomicBool,
    available: AtomicBool,
    unavailable: AtomicBool,
    started: AtomicUsize,
    cancelled: AtomicBool,
    failed: AtomicBool,
    depth_ms: AtomicU32,
    underruns: AtomicU32,
    control_epoch: AtomicUsize,
    pending_edits: Mutex<usize>,
    /// Whether the platform controls the paired input's own recording
    /// level, which then takes the place of the software volume.
    has_level: AtomicBool,
    level: AtomicU32,
    /// Whether the platform controls the paired input's own mute, which
    /// then takes the place of the software mute.
    has_mute: AtomicBool,
    input_muted: AtomicBool,
}

impl Session {
    fn stopped(&self) -> bool {
        self.cancelled.load(Relaxed) || self.failed.load(Relaxed)
    }

    /// Shows a level for a control `show` found, without claiming one.
    fn show_level(&self, volume: f32) {
        self.level.store(volume.to_bits(), Relaxed);
    }

    /// Shows a mute for a control `show` found, without claiming one.
    fn show_mute(&self, muted: bool) {
        self.input_muted.store(muted, Relaxed);
    }

    fn external(&self, epoch: usize) -> bool {
        epoch & 1 == 0 && self.control_epoch.load(Acquire) == epoch
    }

    /// Publishes both controls before making them visible for this mode.
    fn show(&self, volume: Option<f32>, muted: Option<bool>, epoch: usize) {
        if let Some(volume) = volume {
            self.show_level(volume);
        }
        self.has_level.store(volume.is_some(), Relaxed);
        if let Some(muted) = muted {
            self.show_mute(muted);
        }
        self.has_mute.store(muted.is_some(), Relaxed);
        self.control_epoch.store(epoch, Release);
    }

    fn start_listening(&self, cutoff: u64, level: Option<f32>) {
        // A newer queued edit has its own playback request. Keep its slider
        // reading and let the worker confirm it before opening playback.
        let pending = self.pending_edits.lock().unwrap();
        if *pending == 0 {
            if let Some(level) = level {
                self.show_level(level);
            }
            self.audible_from.store(cutoff, Release);
        }
    }

    fn edit(&self, requests: &Sender<Message>, message: Message, publish: impl FnOnce()) {
        let mut pending = self.pending_edits.lock().unwrap();
        if requests.send(message).is_ok() {
            *pending += 1;
            publish();
        }
    }
}

/// What the volume slider or mute button acts on. Each platform module sets
/// `EXTERNAL_CONTROL` to the kind its input controls are, so a build uses
/// the other external kind only in tests.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlKind {
    /// The operating system's control of the paired input.
    System,
    /// The card's own control, which Softsink sets directly.
    Hardware,
    /// Softsink's own playback volume or mute.
    Software,
}

impl ControlKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Hardware => "hardware",
            Self::Software => "software",
        }
    }
}

#[derive(Default)]
pub struct Readings {
    /// The source has a sound card on its USB device.
    pub sound_card: bool,
    pub muted_on_connect: bool,
    pub controls_pending: bool,
    pub available: bool,
    /// The source has a sound card, but audio could not start or has stopped.
    pub unavailable: bool,
    /// The paired input's own recording level, where the platform controls
    /// it and the software volume is not forced.
    pub level: Option<f32>,
    /// The paired input's own mute, where the platform controls it and the
    /// software mute is not forced.
    pub input_muted: Option<bool>,
    pub figures: Option<Figures>,
}

#[derive(Clone, Copy)]
pub struct Figures {
    pub stream_id: usize,
    pub depth_ms: f32,
    pub underruns: u32,
}

type Request = Option<(Source, Arc<Session>)>;

enum Message {
    /// The selected source, with the sender its streams report failures on.
    Select(Option<(Source, Arc<Session>, Sender<Message>)>),
    /// A stream of the selected source failed.
    Failed,
    #[cfg(target_os = "windows")]
    BackendError {
        stream_id: usize,
        endpoint: Endpoint,
        warning: BackendWarning,
    },
    /// A recording level for the paired input.
    Level(f32, usize),
    /// A mute state for the paired input.
    Mute(bool, usize),
    /// Releases the playback mute after any preceding source control edits.
    Listen {
        displayed_level: Option<f32>,
        check_input_mute: bool,
        epoch: usize,
    },
    /// A request to read the paired input's controls now.
    Poll,
    #[cfg(target_os = "android")]
    Quit,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
enum Endpoint {
    Capture,
    Playback,
}

#[cfg(any(target_os = "windows", test))]
struct BackendWarning {
    progress: Arc<AtomicUsize>,
    callbacks: usize,
    deadline: Instant,
    error: cpal::Error,
}

#[cfg(any(target_os = "windows", test))]
fn stalled_backend(warning: &mut Option<BackendWarning>, now: Instant) -> Option<cpal::Error> {
    let pending = warning.as_ref()?;
    if pending.progress.load(Relaxed) != pending.callbacks {
        *warning = None;
    } else if now >= pending.deadline {
        return warning.take().map(|pending| pending.error);
    }
    None
}

/// The playback volume and mute. Where the paired input has a recording
/// level or mute of its own, that replaces the matching one here unless
/// software controls are forced.
#[derive(Default)]
struct Gain {
    volume: AtomicU32,
    muted: AtomicBool,
    /// A mode change advances the epoch. Odd epochs force software volume.
    control_epoch: AtomicUsize,
}

impl Gain {
    fn current(&self, session: &Session) -> f32 {
        let external = session.external(self.control_epoch.load(Acquire));
        if self.muted.load(Relaxed) && !(external && session.has_mute.load(Relaxed)) {
            0.0
        } else if external && session.has_level.load(Relaxed) {
            if f32::from_bits(session.level.load(Relaxed)) == 0.0 {
                0.0
            } else {
                1.0
            }
        } else {
            f32::from_bits(self.volume.load(Relaxed))
        }
    }

    fn refresh_controls(&self, session: &Session, level: Option<&InputLevel>) {
        let epoch = self.control_epoch.load(Acquire);
        if epoch & 1 != 0
            || (cfg!(target_os = "android") && session.stopped())
            || *session.pending_edits.lock().unwrap() != 0
        {
            return;
        }
        let volume = level.and_then(InputLevel::volume);
        if self.control_epoch.load(Acquire) != epoch {
            return;
        }
        let muted = level.and_then(InputLevel::muted);
        // A control read can overlap an edit whose value playback already uses.
        let pending = session.pending_edits.lock().unwrap();
        if *pending == 0 && self.control_epoch.load(Acquire) == epoch {
            session.show(volume, muted, epoch);
        }
    }

    fn accepts_edit(&self, session: &Session, epoch: usize) -> bool {
        self.control_epoch.load(Acquire) == epoch
            && session.external(epoch)
            && (!cfg!(target_os = "android") || !session.stopped())
    }
}

pub struct Audio {
    gain: Arc<Gain>,
    current: Request,
    requests: Sender<Message>,
    #[cfg(target_os = "android")]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Audio {
    pub fn new(volume: f32, muted: bool, forced: bool) -> io::Result<Self> {
        let (requests, receiver) = mpsc::channel();
        let gain = Arc::new(Gain::default());
        let worker_gain = Arc::clone(&gain);
        let worker = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || run(receiver, worker_gain))?;
        let audio = Self {
            gain,
            current: None,
            requests,
            #[cfg(target_os = "android")]
            worker: Some(worker),
        };
        #[cfg(not(target_os = "android"))]
        drop(worker);
        audio.set_gain(volume, muted);
        audio.gain.control_epoch.store(usize::from(forced), Release);
        Ok(audio)
    }

    /// Makes the software volume and mute apply even where the paired
    /// input has its own. Releasing them reads the input's controls again,
    /// since they go unread while forced.
    pub fn force_software(&self, forced: bool) {
        let epoch = self.gain.control_epoch.load(Relaxed);
        if (epoch & 1 != 0) == forced {
            return;
        }
        self.gain.control_epoch.fetch_add(1, Release);
        if !forced {
            let _ = self.requests.send(Message::Poll);
        }
    }

    pub fn set_gain(&self, volume: f32, muted: bool) {
        self.gain.volume.store(unit(volume).to_bits(), Relaxed);
        self.gain.muted.store(muted, Relaxed);
    }

    /// Sets the paired input's own recording level, where `readings`
    /// reports one.
    pub fn set_level(&self, volume: f32) {
        let epoch = self.gain.control_epoch.load(Acquire);
        if let Some((_, session)) = &self.current
            && session.external(epoch)
        {
            let volume = unit(volume);
            session.edit(&self.requests, Message::Level(volume, epoch), || {
                session.show_level(volume);
            });
        }
    }

    /// Mutes or unmutes the paired input itself, where `readings` reports
    /// its mute.
    pub fn set_input_muted(&self, muted: bool) {
        let epoch = self.gain.control_epoch.load(Acquire);
        if let Some((_, session)) = &self.current
            && session.external(epoch)
        {
            session.edit(&self.requests, Message::Mute(muted, epoch), || {
                session.show_mute(muted);
            });
        }
    }

    pub fn listen(&self, displayed_level: Option<f32>, check_input_mute: bool) {
        if let Some((_, session)) = &self.current
            && session.audible_from.load(Acquire) == HELD
        {
            let _ = self.requests.send(Message::Listen {
                displayed_level,
                check_input_mute,
                epoch: self.gain.control_epoch.load(Acquire),
            });
        }
    }

    pub fn readings(&self) -> Readings {
        let Some((_, session)) = &self.current else {
            return Readings::default();
        };
        let stream_id = session.started.load(Acquire);
        let epoch = self.gain.control_epoch.load(Acquire);
        let external = session.external(epoch);
        Readings {
            controls_pending: epoch & 1 == 0 && !external,
            sound_card: session.sound_card.load(Relaxed),
            muted_on_connect: session.audible_from.load(Acquire) == HELD,
            available: session.available.load(Relaxed),
            unavailable: session.unavailable.load(Relaxed),
            level: (external && session.has_level.load(Relaxed))
                .then(|| f32::from_bits(session.level.load(Relaxed))),
            input_muted: (external && session.has_mute.load(Relaxed))
                .then(|| session.input_muted.load(Relaxed)),
            figures: (stream_id != 0 && !session.stopped()).then(|| Figures {
                stream_id,
                depth_ms: f32::from_bits(session.depth_ms.load(Relaxed)),
                underruns: session.underruns.load(Relaxed),
            }),
        }
    }

    pub fn select(&mut self, source: Option<&Source>, mute_on_connect: bool) {
        if self.current.as_ref().map(|(source, _)| source.id.as_str())
            == source.map(|source| source.id.as_str())
        {
            return;
        }
        if let Some((_, session)) = self.current.take() {
            session.cancelled.store(true, Relaxed);
        }
        // The lookup runs here rather than on the worker, so readings show
        // whether the source has a sound card as soon as it is selected.
        self.current = source.map(|source| {
            let session = Session {
                audible_from: AtomicU64::new(if mute_on_connect { HELD } else { 0 }),
                sound_card: has_sound_card(source).into(),
                ..Session::default()
            };
            (source.clone(), Arc::new(session))
        });
        let selected = self.current.clone();
        let _ = self.requests.send(Message::Select(
            selected.map(|(source, session)| (source, session, self.requests.clone())),
        ));
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.select(None, false);
        #[cfg(target_os = "android")]
        if let Some(worker) = self.worker.take() {
            let _ = self.requests.send(Message::Quit);
            let _ = worker.join();
        }
    }
}

/// Scales per-channel levels so the loudest becomes `target`, keeping the
/// balance between channels, as system sound settings do. Channels all at
/// zero take `target` each.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", test))]
pub(crate) fn rescale(levels: &[f32], target: f32) -> Vec<f32> {
    let loudest = levels.iter().copied().fold(0.0, f32::max);
    levels
        .iter()
        .map(|&level| {
            if loudest > 0.0 {
                level * target / loudest
            } else {
                target
            }
        })
        .collect()
}

/// The balance between an input's channels at its last level above zero,
/// so turning the level down to zero and back up restores it.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", test))]
#[derive(Default)]
pub(crate) struct Balance(std::cell::RefCell<Vec<f32>>);

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", test))]
impl Balance {
    /// Scales `levels` so the loudest becomes `target`, using the last
    /// balance above zero when every level is zero.
    pub(crate) fn scale(&self, levels: &[f32], target: f32) -> Vec<f32> {
        let mut balance = self.0.borrow_mut();
        if levels.iter().any(|&level| level > 0.0) {
            balance.clear();
            balance.extend_from_slice(levels);
        } else if balance.len() == levels.len() {
            return rescale(&balance, target);
        }
        rescale(levels, target)
    }
}

/// Clamps a volume to the unit range.
pub(crate) fn unit(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[derive(Default)]
struct ControlEdits {
    level: Option<(f32, usize)>,
    mute: Option<(bool, usize)>,
    count: usize,
}

impl ControlEdits {
    fn drain(mut message: Message, requests: &Receiver<Message>) -> (Self, Option<Message>) {
        let mut edits = Self::default();
        loop {
            match message {
                Message::Level(volume, epoch) => edits.level = Some((volume, epoch)),
                Message::Mute(muted, epoch) => edits.mute = Some((muted, epoch)),
                other => return (edits, Some(other)),
            }
            edits.count += 1;
            match requests.try_recv() {
                Ok(next) => message = next,
                Err(_) => return (edits, None),
            }
        }
    }
}

#[cfg(not(target_os = "android"))]
fn write_level(level: &InputLevel, target: f32, held: bool) -> Option<f32> {
    let before = held.then(|| level.volume()).flatten();
    if !level.set_volume(target) || !held {
        return None;
    }
    let actual = level.volume()?;
    // A successful system write can land on a discrete device step. Compare
    // against the device reading taken before the write, in the same worker.
    (level_matches(actual, target)
        || before.is_some_and(|before| (actual - target).abs() < (before - target).abs()))
    .then_some(actual)
}

fn level_matches(actual: f32, target: f32) -> bool {
    (actual - target).abs() <= 4.0 * f32::EPSILON * target
}

/// The input can report the displayed value directly or the step it applied
/// for that request. A cached display value alone cannot confirm an edit.
fn confirmed_level(
    displayed: Option<f32>,
    actual: Option<f32>,
    written: Option<(f32, f32)>,
) -> bool {
    match (displayed, actual) {
        (None, None) => true,
        (Some(target), Some(actual)) => {
            level_matches(actual, target)
                || written.is_some_and(|(requested, step)| {
                    requested == target && level_matches(actual, step)
                })
        }
        _ => false,
    }
}

fn run(requests: Receiver<Message>, gain: Arc<Gain>) {
    let mut current: Option<(Source, Arc<Session>, Sender<Message>)> = None;
    // USB claims outlive the capture stream while the selected source retries.
    #[cfg(target_os = "android")]
    let mut device = None;
    // The open streams, and when they opened until they first play.
    let mut playing: Option<(Streams, Option<Instant>)> = None;
    // The paired input's own recording level and mute, polled so the
    // controls follow changes made outside Softsink. A read soon after an
    // edit can predate the edit, so polls wait a moment after one.
    let mut level: Option<InputLevel> = None;
    let mut written_level = None;
    let mut edited = Instant::now();
    let mut stream_id = 0;
    let mut retry = true;
    let mut pending = None;
    #[cfg(target_os = "windows")]
    let mut backend_warnings = [None, None];
    // Set once a failure is printed, and cleared when audio plays or the
    // source changes, so each outage prints one line.
    let reported = Arc::new(AtomicBool::new(false));
    loop {
        #[cfg(target_os = "windows")]
        let checking_backend = if let (Some(_), Some((_, session, wake))) = (&playing, &current) {
            if backend_warnings.iter().any(Option::is_some) {
                let now = Instant::now();
                if let Some(error) = backend_warnings
                    .iter_mut()
                    .find_map(|warning| stalled_backend(warning, now))
                {
                    stream_failed(session, &reported, wake, error);
                }
            }
            backend_warnings.iter().any(Option::is_some)
        } else {
            backend_warnings = [None, None];
            false
        };
        let message = match pending.take() {
            Some(message) => Ok(message),
            None => match &playing {
                Some((_, Some(_))) => requests.recv_timeout(Duration::from_millis(50)),
                None if current.is_some() && retry => requests.recv_timeout(Duration::from_secs(1)),
                #[cfg(target_os = "windows")]
                Some(_) if checking_backend => requests.recv_timeout(Duration::from_millis(500)),
                _ if level.is_some() => requests.recv_timeout(Duration::from_millis(500)),
                _ => requests.recv().map_err(|_| RecvTimeoutError::Disconnected),
            },
        };
        if (matches!(message, Ok(Message::Poll))
            || matches!(message, Err(RecvTimeoutError::Timeout))
                && edited.elapsed() >= Duration::from_secs(1))
            && let Some((_, session, _)) = &current
        {
            gain.refresh_controls(session, level.as_ref());
        }
        match message {
            #[cfg(target_os = "android")]
            Ok(Message::Quit) => return,
            Ok(Message::Select(selected)) => {
                playing = None;
                level = None;
                written_level = None;
                #[cfg(target_os = "android")]
                {
                    device = None;
                }
                current = selected;
                retry = true;
                reported.store(false, Relaxed);
            }
            Ok(message @ (Message::Level(..) | Message::Mute(..))) => {
                let (edits, next) = ControlEdits::drain(message, &requests);
                pending = next;
                if let Some((_, session, _)) = &current {
                    if let Some(level) = &level {
                        if let Some((volume, epoch)) = edits.level {
                            let active = || gain.accepts_edit(session, epoch);
                            written_level = None;
                            if active() {
                                #[cfg(target_os = "android")]
                                let applied = level.set_volume(volume, active);
                                #[cfg(not(target_os = "android"))]
                                let applied = write_level(
                                    level,
                                    volume,
                                    session.audible_from.load(Acquire) == HELD,
                                );
                                written_level = applied.map(|actual| (volume, actual));
                                edited = Instant::now();
                            }
                        }
                        if let Some((muted, epoch)) = edits.mute {
                            let active = || gain.accepts_edit(session, epoch);
                            if active() {
                                level.set_muted(
                                    muted,
                                    #[cfg(target_os = "android")]
                                    active,
                                );
                                edited = Instant::now();
                            }
                        }
                    }
                    *session.pending_edits.lock().unwrap() -= edits.count;
                }
                continue;
            }
            Ok(Message::Listen {
                displayed_level,
                check_input_mute,
                epoch,
            }) => {
                if let Some((_, session, _)) = &current
                    && session.audible_from.load(Acquire) == HELD
                {
                    let external = session.external(epoch);
                    let actual = if external {
                        level.as_ref().and_then(InputLevel::volume)
                    } else {
                        None
                    };
                    let applied = confirmed_level(displayed_level, actual, written_level)
                        && (!check_input_mute
                            || level.as_ref().and_then(InputLevel::muted) == Some(false));
                    if applied
                        && !session.stopped()
                        && gain.control_epoch.load(Acquire) == epoch
                        && let Some((_streams, _)) = &playing
                    {
                        #[cfg(not(target_os = "android"))]
                        let nanos = _streams.0.now().as_nanos();
                        #[cfg(target_os = "android")]
                        let nanos = crate::platform::monotonic_now().as_nanos();
                        session.start_listening(nanos as u64, actual);
                    } else {
                        gain.refresh_controls(session, level.as_ref());
                    }
                }
                continue;
            }
            Ok(Message::Poll) => continue,
            #[cfg(target_os = "windows")]
            Ok(Message::BackendError {
                stream_id: warned_stream,
                endpoint,
                warning,
            }) => {
                if playing.is_some() && warned_stream == stream_id {
                    backend_warnings[endpoint as usize] = Some(warning);
                }
                continue;
            }
            // Both streams can report one outage. The second report must not
            // cut short the wait before the next attempt.
            Ok(Message::Failed) if playing.is_none() => continue,
            Ok(Message::Failed) | Err(RecvTimeoutError::Timeout) => {
                if let Some((_, opened)) = &mut playing
                    && let Some((_, session, _)) = &current
                {
                    if session.stopped() {
                        playing = None;
                        if session.failed.load(Relaxed) {
                            session.unavailable.store(true, Relaxed);
                        }
                    } else if session.started.load(Relaxed) != 0 {
                        *opened = None;
                        reported.store(false, Relaxed);
                        session.unavailable.store(false, Relaxed);
                    } else if opened.is_some_and(|at| at.elapsed() >= START_TIMEOUT) {
                        session.failed.store(true, Relaxed);
                        start_failed(session, &reported, "Audio playback timed out");
                        playing = None;
                    }
                    #[cfg(target_os = "android")]
                    if playing.is_none() {
                        level = None;
                        session.show(None, None, gain.control_epoch.load(Relaxed));
                    }
                    continue;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let Some((source, session, wake)) = &current else {
            continue;
        };
        if !retry || session.cancelled.load(Relaxed) {
            continue;
        }
        // A sound card can register after its video node, so a source
        // without one is looked up again on the next pass.
        let Some(pair) = paired_input(
            source,
            #[cfg(target_os = "android")]
            &mut device,
        ) else {
            continue;
        };
        session.sound_card.store(true, Relaxed);
        session.started.store(0, Relaxed);
        session.failed.store(false, Relaxed);
        session.underruns.store(0, Relaxed);
        stream_id += 1;
        #[cfg(target_os = "windows")]
        {
            backend_warnings = [None, None];
        }
        let result = pair().and_then(|(device, host, input_level)| {
            // A reopened input can lose the controls it had. Forced
            // controls stay unread until released.
            gain.refresh_controls(session, input_level.as_ref());
            written_level = None;
            level = input_level;
            open((device, host), session, &gain, &reported, wake, stream_id)
        });
        match result {
            Ok(Some(streams)) => playing = Some((streams, Some(Instant::now()))),
            Ok(None) => session.unavailable.store(true, Relaxed),
            Err(error) => {
                #[cfg(target_os = "android")]
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::Unsupported)
                {
                    retry = false;
                    device = None;
                }
                start_failed(session, &reported, error);
            }
        }
        #[cfg(target_os = "android")]
        if playing.is_none() {
            level = None;
            session.show(None, None, gain.control_epoch.load(Relaxed));
        }
    }
}

fn start_failed(session: &Session, reported: &AtomicBool, error: impl std::fmt::Display) {
    session.unavailable.store(true, Relaxed);
    if !reported.swap(true, Relaxed) {
        eprintln!("Could not start audio: {error}");
    }
}

fn stream_config(config: cpal::SupportedStreamConfig) -> StreamConfig {
    let mut stream = config.config();
    if let SupportedBufferSize::Range { min, max } = *config.buffer_size() {
        let frames = (u64::from(stream.sample_rate) * BUFFER_FRAMES as u64 / 48_000) as u32;
        stream.buffer_size = BufferSize::Fixed(frames.clamp(min, max));
    }
    stream
}

fn stream_error(
    session: Arc<Session>,
    reported: Arc<AtomicBool>,
    wake: Sender<Message>,
    #[cfg(target_os = "windows")] (stream_id, endpoint, progress): (
        usize,
        Endpoint,
        Arc<AtomicUsize>,
    ),
) -> impl FnMut(cpal::Error) {
    #[cfg(target_os = "windows")]
    let mut last_warned_callback = None;
    move |error| match error.kind() {
        ErrorKind::DeviceNotAvailable
        | ErrorKind::HostUnavailable
        | ErrorKind::StreamInvalidated
        | ErrorKind::UnsupportedConfig => {
            stream_failed(&session, &reported, &wake, error);
        }
        // WASAPI can report BackendError when its thread exits or when
        // raising its priority fails and callbacks continue.
        #[cfg(target_os = "windows")]
        ErrorKind::BackendError if !session.stopped() => {
            let callbacks = progress.load(Relaxed);
            if last_warned_callback != Some(callbacks) {
                last_warned_callback = Some(callbacks);
                let grace = if callbacks == 0 {
                    START_TIMEOUT
                } else {
                    BACKEND_ERROR_TIMEOUT
                };
                let _ = wake.send(Message::BackendError {
                    stream_id,
                    endpoint,
                    warning: BackendWarning {
                        progress: Arc::clone(&progress),
                        callbacks,
                        deadline: Instant::now() + grace,
                        error,
                    },
                });
            }
        }
        _ => {}
    }
}

fn stream_failed(
    session: &Session,
    reported: &AtomicBool,
    wake: &Sender<Message>,
    error: impl std::fmt::Display,
) {
    if !session.cancelled.load(Relaxed) && !session.failed.swap(true, Relaxed) {
        if !reported.swap(true, Relaxed) {
            eprintln!("Audio stopped: {error}");
        }
        let _ = wake.send(Message::Failed);
    }
}

pub(crate) struct CaptureWriter {
    fade_in: bool,
    gain: Arc<Gain>,
    session: Arc<Session>,
    block: Arc<AtomicUsize>,
    producer: rtrb::Producer<[f32; 2]>,
}

impl CaptureWriter {
    pub(crate) fn stopped(&self) -> bool {
        self.session.stopped()
    }

    pub(crate) fn write(&mut self, captured: u64, frames: impl ExactSizeIterator<Item = [f32; 2]>) {
        if self.stopped() {
            return;
        }
        self.block.store(frames.len(), Relaxed);
        let count = frames.len().min(self.producer.slots());
        if count == 0 {
            return;
        }
        if let Ok(chunk) = self.producer.write_chunk_uninit(count) {
            if captured < self.session.audible_from.load(Acquire)
                || (self.fade_in && self.gain.current(&self.session) == 0.0)
            {
                chunk.fill_from_iter(std::iter::repeat_n([0.0; 2], count));
            } else if std::mem::take(&mut self.fade_in) {
                let ramp = frames.enumerate().map(|(i, [l, r])| {
                    let gain = (i + 1) as f32 / count as f32;
                    [l * gain, r * gain]
                });
                chunk.fill_from_iter(ramp);
            } else {
                chunk.fill_from_iter(frames);
            }
        }
    }
}

fn open(
    (input, host): (CaptureInput, Host),
    session: &Arc<Session>,
    gain: &Arc<Gain>,
    reported: &Arc<AtomicBool>,
    wake: &Sender<Message>,
    stream_id: usize,
) -> Result<Option<Streams>, Box<dyn Error>> {
    session.available.store(true, Relaxed);
    let output = host
        .default_output_device()
        .ok_or("No default audio output")?;
    #[cfg(not(target_os = "android"))]
    let input_config = stream_config(input.default_input_config()?);
    #[cfg(not(target_os = "android"))]
    let input_rate = input_config.sample_rate as usize;
    #[cfg(target_os = "android")]
    let input_rate = input.rate as usize;
    let output_config = stream_config(output.default_output_config()?);
    let output_channels = usize::from(output_config.channels);
    let base_ratio = f64::from(output_config.sample_rate) / input_rate as f64;
    let target = (input_rate * CUSHION_MS / 1000).max(1);
    // One second holds the reserve for the largest capture block.
    let (producer, mut consumer) = RingBuffer::new(input_rate);
    let filter = SincInterpolationParameters::new(96, WindowFunction::BlackmanHarris2);
    let mut resampler = Async::<f32>::new_sinc(
        base_ratio,
        1.0 / (1.0 - MAX_DRIFT),
        &filter,
        BUFFER_FRAMES,
        2,
        FixedAsync::Output,
    )?;
    let mut input_frames = vec![[0.0; 2]; resampler.input_frames_max()];
    let mut output_frames = vec![[0.0; 2]; resampler.output_frames_max()];

    let capture_block = Arc::new(AtomicUsize::new(0));
    // Capture timestamps are relative to the stream. A retry starts with
    // fresh buffers and keeps the session's mute choice.
    let held = session.audible_from.load(Acquire) == HELD;
    if !held {
        session.audible_from.store(0, Release);
    }
    let writer = CaptureWriter {
        fade_in: held,
        gain: Arc::clone(gain),
        session: Arc::clone(session),
        block: Arc::clone(&capture_block),
        producer,
    };
    #[cfg(not(target_os = "android"))]
    let capture = {
        let mut writer = writer;
        let channels = usize::from(input_config.channels);
        #[cfg(target_os = "windows")]
        let progress = Arc::new(AtomicUsize::new(0));
        #[cfg(target_os = "windows")]
        let callbacks = Arc::clone(&progress);
        input.build_input_stream(
            input_config,
            move |data: &[f32], info| {
                #[cfg(target_os = "windows")]
                callbacks.fetch_add(1, Relaxed);
                writer.write(
                    info.timestamp().capture.as_nanos() as u64,
                    data.chunks_exact(channels)
                        .map(|frame| [frame[0], frame.get(1).copied().unwrap_or(frame[0])]),
                );
            },
            stream_error(
                Arc::clone(session),
                Arc::clone(reported),
                wake.clone(),
                #[cfg(target_os = "windows")]
                (stream_id, Endpoint::Capture, progress),
            ),
            None,
        )?
    };

    let gain = Arc::clone(gain);
    let mut previous_gain = gain.current(session);
    let mut priming = true;
    let output_session = Arc::clone(session);
    #[cfg(target_os = "windows")]
    let progress = Arc::new(AtomicUsize::new(0));
    #[cfg(target_os = "windows")]
    let callbacks = Arc::clone(&progress);
    let playback = output.build_output_stream(
        output_config,
        move |data: &mut [f32], _| {
            #[cfg(target_os = "windows")]
            callbacks.fetch_add(1, Relaxed);
            data.fill(0.0);
            let frames = data.len() / output_channels;
            if frames == 0 || output_session.stopped() {
                return;
            }

            let mut fill = consumer.slots();
            let expected = (frames as f64 / base_ratio).ceil() as usize;
            // Leave enough queued frames to play until the next capture block.
            let reserve = target.max(capture_block.load(Relaxed));
            let desired = reserve + expected;
            if fill > desired + reserve {
                let skip = fill - desired;
                consumer
                    .read_chunk(skip)
                    .expect("queued frames")
                    .commit(skip);
                fill = desired;
                resampler.reset();
            }

            let gain = gain.current(&output_session);
            let mut played = false;
            if !priming || fill >= desired {
                priming = false;
                let adjustment = ratio_adjustment(fill.saturating_sub(expected), reserve);
                let gain_step = (gain - previous_gain) / frames as f32;
                for chunk in
                    data[..frames * output_channels].chunks_mut(BUFFER_FRAMES * output_channels)
                {
                    let count = chunk.len() / output_channels;
                    resampler.set_chunk_size(count).expect("output block size");
                    resampler
                        .set_resample_ratio_relative(1.0 + adjustment, true)
                        .expect("bounded drift");
                    let needed = resampler.input_frames_next();
                    if consumer.slots() < needed {
                        output_session.underruns.fetch_add(1, Relaxed);
                        resampler.reset();
                        priming = true;
                        break;
                    }

                    let (_, _) = consumer.pop_partial_slice(&mut input_frames[..needed]);
                    let input = InterleavedSlice::new(input_frames.as_flattened(), 2, needed)
                        .expect("input block size");
                    let mut output =
                        InterleavedSlice::new_mut(output_frames.as_flattened_mut(), 2, count)
                            .expect("output block size");
                    let (_, written) = resampler
                        .process_into_buffer(&input, &mut output, None)
                        .expect("resampler buffer sizes");

                    for (frame, &[left, right]) in chunk
                        .chunks_exact_mut(output_channels)
                        .zip(&output_frames[..written])
                    {
                        previous_gain += gain_step;
                        if let [mono] = frame {
                            *mono = (left + right) * 0.5 * previous_gain;
                        } else {
                            frame[0] = left * previous_gain;
                            frame[1] = right * previous_gain;
                        }
                    }
                    played |= written != 0;
                }
            }
            previous_gain = gain;
            let depth_ms = consumer.slots() as f32 * 1000.0 / input_rate as f32;
            output_session.depth_ms.store(depth_ms.to_bits(), Relaxed);
            if played || cfg!(target_os = "android") {
                output_session.started.store(stream_id, Release);
            }
        },
        stream_error(
            Arc::clone(session),
            Arc::clone(reported),
            wake.clone(),
            #[cfg(target_os = "windows")]
            (stream_id, Endpoint::Playback, progress),
        ),
        None,
    )?;

    if session.stopped() {
        return Ok(None);
    }
    #[cfg(not(target_os = "android"))]
    capture.play()?;
    #[cfg(target_os = "android")]
    let capture = {
        let session = Arc::clone(session);
        let reported = Arc::clone(reported);
        let wake = wake.clone();
        input.start(writer, move |error| {
            stream_failed(&session, &reported, &wake, error);
        })?
    };
    playback.play()?;
    Ok(Some((capture, playback)))
}

fn ratio_adjustment(fill: usize, target: usize) -> f64 {
    ((1.0 - fill as f64 / target as f64) * 0.002).clamp(-MAX_DRIFT, MAX_DRIFT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_warnings_check_progress_on_the_reporting_endpoint() {
        let capture = Arc::new(AtomicUsize::new(1));
        let playback = Arc::new(AtomicUsize::new(1));
        let now = Instant::now();
        let deadline = now + BACKEND_ERROR_TIMEOUT;
        let warning = |progress| {
            Some(BackendWarning {
                progress,
                callbacks: 1,
                deadline,
                error: ErrorKind::BackendError.into(),
            })
        };
        let mut capture_warning = warning(Arc::clone(&capture));
        let mut playback_warning = warning(Arc::clone(&playback));
        assert_eq!(stalled_backend(&mut capture_warning, now), None);
        assert_eq!(stalled_backend(&mut playback_warning, now), None);

        playback.fetch_add(1, Relaxed);
        assert_eq!(stalled_backend(&mut playback_warning, deadline), None);
        assert!(playback_warning.is_none());
        assert_eq!(
            stalled_backend(&mut capture_warning, deadline),
            Some(ErrorKind::BackendError.into())
        );
        assert!(capture_warning.is_none());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn connect_mute_lasts_until_the_first_edit_and_resets_for_the_next_source() {
        let (requests, messages) = mpsc::channel();
        let mut audio = Audio {
            gain: Arc::new(Gain::default()),
            current: None,
            requests,
        };
        let source = Source {
            id: "A".into(),
            name: "A".into(),
        };
        audio.select(Some(&source), true);
        let Message::Select(Some((_, first, _))) = messages.try_recv().unwrap() else {
            panic!("expected a selected source");
        };
        first.show(Some(0.75), Some(false), 0);
        assert!(audio.readings().muted_on_connect);
        assert_eq!(audio.readings().input_muted, Some(false));
        assert_eq!(audio.readings().level, Some(0.75));
        audio.set_gain(0.5, false);
        audio.force_software(true);
        assert_eq!(first.audible_from.load(Acquire), HELD);
        assert!(messages.try_recv().is_err());
        audio.force_software(false);
        assert!(matches!(messages.try_recv(), Ok(Message::Poll)));
        assert!(audio.readings().controls_pending);
        first.show(Some(0.75), Some(false), 2);
        assert!(!audio.readings().controls_pending);

        audio.select(Some(&source), false);
        assert!(audio.readings().muted_on_connect);
        audio.set_level(0.25);
        audio.listen(Some(0.25), false);
        assert!(audio.readings().muted_on_connect);
        assert!(matches!(messages.try_recv(), Ok(Message::Level(0.25, 2))));
        assert!(matches!(
            messages.try_recv(),
            Ok(Message::Listen {
                displayed_level: Some(0.25),
                ..
            })
        ));
        // A later edit still requests playback while the worker confirms the first.
        audio.listen(Some(0.2), false);
        assert!(matches!(
            messages.try_recv(),
            Ok(Message::Listen {
                displayed_level: Some(0.2),
                ..
            })
        ));
        first.audible_from.store(10, Release);
        audio.select(Some(&source), true);
        audio.listen(None, false);
        assert!(!audio.readings().muted_on_connect);
        assert!(messages.try_recv().is_err());

        let other = Source {
            id: "B".into(),
            name: "B".into(),
        };
        audio.select(Some(&other), true);
        assert!(audio.readings().muted_on_connect);
        audio.select(Some(&source), false);
        assert!(!audio.readings().muted_on_connect);
        assert_eq!(
            audio.current.as_ref().unwrap().1.audible_from.load(Acquire),
            0
        );
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_device_level_must_match_the_request_before_playback_opens() {
        assert!(!level_matches(0.85, 0.10));
        assert!(!level_matches(0.01, 0.0));
        for target in [0.0_f32, 0.001, 0.1, 0.333, 0.875, 1.0] {
            assert!(level_matches(target.powi(3).cbrt(), target));
        }
    }

    #[test]
    fn a_speaker_click_checks_the_displayed_level_and_the_confirmed_device_step() {
        assert!(!confirmed_level(Some(0.1), Some(0.85), None));
        assert!(confirmed_level(Some(0.1), Some(0.1), None));
        assert!(confirmed_level(Some(0.33), Some(0.35), Some((0.33, 0.35))));
        assert!(!confirmed_level(Some(0.33), Some(0.85), Some((0.33, 0.35))));
        assert!(!confirmed_level(None, Some(0.85), None));
    }

    #[test]
    fn a_confirmed_zero_silences_the_card_before_the_held_capture_opens() {
        let session = Arc::new(Session {
            audible_from: HELD.into(),
            ..Session::default()
        });
        session.show(Some(0.01), Some(false), 0);
        let (producer, mut consumer) = RingBuffer::new(4);
        let mut writer = CaptureWriter {
            gain: Arc::default(),
            session: Arc::clone(&session),
            fade_in: true,
            block: Default::default(),
            producer,
        };
        *session.pending_edits.lock().unwrap() = 1;
        session.start_listening(10, Some(0.0));
        assert_eq!(session.audible_from.load(Acquire), HELD);
        *session.pending_edits.lock().unwrap() = 0;
        session.start_listening(11, Some(0.0));
        assert_eq!(session.audible_from.load(Acquire), 11);
        assert_eq!(writer.gain.current(&session), 0.0);
        writer.write(12, [[1.0; 2]; 2].into_iter());
        assert_eq!(consumer.pop().unwrap(), [0.0; 2]);
        assert_eq!(consumer.pop().unwrap(), [0.0; 2]);
    }

    #[test]
    fn first_live_samples_follow_the_applied_edit_even_if_capture_delivers_them_late() {
        let session = Arc::new(Session {
            audible_from: HELD.into(),
            ..Session::default()
        });
        let (producer, mut consumer) = RingBuffer::new(12);
        let mut writer = CaptureWriter {
            gain: Arc::new(Gain {
                volume: 1.0_f32.to_bits().into(),
                ..Gain::default()
            }),
            session: Arc::clone(&session),
            fade_in: true,
            block: Default::default(),
            producer,
        };
        let block = || [[1.0, -1.0]; 2].into_iter();
        writer.write(8, block());
        writer.write(9, block());
        session.audible_from.store(11, Release);
        writer.write(10, block());
        writer.write(11, block());
        writer.write(12, block());
        for _ in 0..6 {
            assert_eq!(consumer.pop().unwrap(), [0.0; 2]);
        }
        assert_eq!(consumer.pop().unwrap(), [0.5, -0.5]);
        for _ in 0..3 {
            assert_eq!(consumer.pop().unwrap(), [1.0, -1.0]);
        }
    }

    #[test]
    fn edits_keep_only_the_latest_values_before_the_next_command() {
        let (send, receive) = mpsc::channel();
        for message in [
            Message::Mute(true, 0),
            Message::Level(0.5, 0),
            Message::Mute(false, 0),
            Message::Poll,
            Message::Level(0.25, 2),
        ] {
            send.send(message).unwrap();
        }
        let (edits, pending) = ControlEdits::drain(Message::Level(1.0, 0), &receive);
        assert_eq!(edits.level, Some((0.5, 0)));
        assert_eq!(edits.mute, Some((false, 0)));
        assert_eq!(edits.count, 4);
        assert!(matches!(pending, Some(Message::Poll)));
        assert!(matches!(receive.try_recv(), Ok(Message::Level(0.25, 2))));
    }

    #[test]
    fn external_zero_is_silent_and_force_changes_wait_for_fresh_controls() {
        let gain = Gain::default();
        gain.volume.store(0.5_f32.to_bits(), Relaxed);
        let session = Session::default();
        session.show(Some(0.0), None, 0);
        assert_eq!(gain.current(&session), 0.0);

        gain.control_epoch.store(1, Release);
        assert_eq!(gain.current(&session), 0.5);
        assert!(!gain.accepts_edit(&session, 0));

        gain.control_epoch.store(2, Release);
        assert_eq!(gain.current(&session), 0.5);
        assert!(!gain.accepts_edit(&session, 0));
        assert!(!gain.accepts_edit(&session, 2));

        session.show(Some(0.25), None, 2);
        assert!(gain.accepts_edit(&session, 2));
        assert_eq!(gain.current(&session), 1.0);
    }

    #[test]
    fn a_balance_survives_a_level_of_zero() {
        let balance = Balance::default();
        assert_eq!(balance.scale(&[0.5, 0.25], 0.0), vec![0.0, 0.0]);
        assert_eq!(balance.scale(&[0.0, 0.0], 1.0), vec![1.0, 0.5]);
        assert_eq!(balance.scale(&[0.0], 0.4), vec![0.4]);
    }

    #[test]
    fn rescaling_keeps_the_balance_between_channels() {
        assert_eq!(rescale(&[0.5, 0.25], 1.0), vec![1.0, 0.5]);
        assert_eq!(rescale(&[0.0, 0.0], 0.4), vec![0.4, 0.4]);
        assert!(rescale(&[], 0.4).is_empty());
    }

    #[test]
    fn ratio_correction_returns_fill_to_target() {
        for reserve in [480, 2048] {
            assert_eq!(ratio_adjustment(reserve, reserve), 0.0);
            assert!(ratio_adjustment(reserve / 2, reserve) > 0.0);
            assert!(ratio_adjustment(reserve * 2, reserve) < 0.0);
            assert_eq!(ratio_adjustment(reserve * 100, reserve), -MAX_DRIFT);
            assert!(ratio_adjustment(0, reserve) <= MAX_DRIFT);
        }
    }
}
