//! Annotate (macOS, Linux, and Windows): Scrawl's capture engine, the
//! `scrawl-capture` crate, hosted inside Hex (`docs/hex-annotation.md`). Everything here is shared; what differs
//! by OS is the engine's own platform adapter (ScreenCaptureKit; the portal,
//! PipeWire and VA-API; or Windows.Graphics.Capture), where the audio
//! timeline comes from (`DictationAudio` on macOS, the Linux and Windows
//! listeners' [`ListenerTimeline`]), "While dictating" ([`Environment`]),
//! the transcriber, and the clipboard.
//!
//! The engine records the screen and writes the bundle; Hex owns the
//! microphone and the model. A capture copies audio from the dictation
//! timeline through a bounded sink (no second stream) and hands it to
//! `SealedCapture::finish` ([`AudioIn::External`]), and its words come from
//! the dictation engine's loaded model as foreground work. The engine runs
//! with [`SharedResources::none`]: no ingest server, delivery retries, or
//! global shortcuts. [`CaptureHost::start`] runs while either Annotate
//! (`capture.enabled`) or screen recording (`screen_recording_on`) is on,
//! and each feature authorizes only its own commands and services.
//!
//! Slippy visual sessions share the microphone lease and model, bypassing
//! the standalone bundle, recording, and clipboard paths.
//! While a capture records it holds a recording-environment session with
//! "While dictating" (`recording_audio_behavior`, read at each start),
//! released when it stops, is cancelled, or Hex quits; dictation's own
//! session composes with it.
//!
//! Views never reach into the host: every change to a capture (started,
//! the screen recording, stopped, the engine's stages, settled) publishes
//! one [`CaptureSnapshot`], which [`snapshot`] reads and [`watch`] wakes on.

use std::fs;
use std::fs::DirBuilder;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::audio::CaptureInstant;
#[cfg(target_os = "macos")]
pub use crate::audio::recording_environment::RecordingEnvironmentController as Environment;
#[cfg(target_os = "macos")]
use crate::audio::recording_environment::RecordingEnvironmentSession as Quiet;
use crate::control::{ControlReply, ScrawlCaptureAction, ScrawlCaptureReport, ScrawlCaptureState};
#[cfg(target_os = "macos")]
use crate::dictation::audio::DictationAudio;
use crate::transcription::engine::TranscriptionEngine;
use crate::transcription::models::{ModelRuntime, TranscriptionModelId};
use color_eyre::eyre::{Result, WrapErr, eyre};
use scrawl_capture::audio::RecordedAudio;
use scrawl_capture::capture::{
    AudioIn, ConfigSource, Event, Host, InputSink, MovieQuality, OwnWindows,
    SharedCaptureTelemetry, SharedResources, Stage, Start, Target,
};
use scrawl_capture::handoff::EngineConfig;
use scrawl_capture::hosted_input::{HostInput, HostedInput, Modifiers};
use scrawl_capture::model::WordTiming;
use scrawl_capture::transcribe::Transcriber;

pub(crate) mod annotate_read;
mod capsule_keys;
mod collector;
use collector::collect;
#[cfg(target_os = "macos")]
pub(crate) mod context_probe;
mod delivery;
#[cfg(target_os = "macos")]
pub use delivery::on_clip_written;
#[cfg(target_os = "macos")]
pub(crate) use delivery::{ClipHandoff, ClipPresented};
pub(crate) mod drawing;
mod engine;
mod features;
use features::Features;
mod handoff;
mod hud;
// `hex annotate`'s folder commands; Windows has no control transport for
// them yet.
#[cfg_attr(target_os = "windows", allow(dead_code))]
mod library;
#[cfg(test)]
mod log_privacy_tests;
mod microphone;
mod outcomes;
mod own_windows;
#[cfg(test)]
mod recording_tests;
pub(crate) use microphone::recording_level;
#[cfg(hex_capture)]
pub(crate) mod paste_source;
mod permissions;
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod portable_delivery;
mod replay;
pub(crate) mod routing;
#[cfg(target_os = "macos")]
mod screen_access;
mod sink;
pub(crate) mod staging;
mod timeline;
#[cfg(target_os = "macos")]
pub(crate) mod visual;
mod wav_file;
mod words;

#[cfg(all(test, target_os = "macos"))]
use drawing::DRAW_HOLD;
#[cfg(test)]
use drawing::end_stroke;
#[cfg(all(test, target_os = "linux"))]
use drawing::ink_points;
#[cfg(target_os = "linux")]
pub use drawing::{InkSpace, draw, pen_button};
pub use drawing::{
    KeyUp, annotate_key_down, annotate_key_up, drawing, exit_drawing, pen_on, toggle_pen,
};
#[cfg(test)]
use outcomes::Feed;
pub use outcomes::snapshot;
use outcomes::{CaptureEnd, LIVE_OUTCOMES, Outcomes, SharedOutcomes, lock};
pub use outcomes::{CaptureSnapshot, SettledCapture, watch};
#[cfg(test)]
pub use outcomes::{FinishingCapture, RecordingCapture};

#[cfg(not(target_os = "macos"))]
pub(crate) use handoff::copy_to_clipboard;
#[cfg(target_os = "linux")]
pub(crate) use handoff::with_linux_paster;
use handoff::{HandOff, copy_bundle, spawn_hand_off};
#[cfg(target_os = "macos")]
pub use own_windows::DIM_WINDOWS;
#[cfg(all(target_os = "macos", hex_capture))]
pub(crate) use own_windows::is_hud_window;
use own_windows::{CapsulePill, OWN_WINDOWS, own_windows_of};
pub use own_windows::{
    DisplaySpace, OwnWindow, display_space_at, exclude_window, own_windows_recorded,
    pixels_per_point, record_own_windows, set_capsule_pill,
};
#[cfg(all(target_os = "macos", hex_capture))]
pub use own_windows::{
    HudWindowRegistration, history_window, register_hud_window, set_history_window,
    sync_screenshot_pin_windows,
};
#[cfg(target_os = "linux")]
pub use own_windows::{capsule_margin, capsule_pill, set_capsule_margin};
#[cfg(test)]
use own_windows::{on_pill, panel_origin};

/// Explicitly allows (or clears) one Hex overlay window in recordings even
/// when `capture.show_overlays_in_recordings` is off. Private HUD windows
/// stay excluded regardless.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn allow_own_window_in_capture(window: Option<u32>) {
    #[cfg(all(target_os = "macos", hex_capture))]
    let window = window.filter(|&id| !is_hud_window(id));
    own_windows::allow_own_window_in_capture(window);
}

pub use library::{
    explain as explain_capture, list as list_captures, send as send_capture, show as show_capture,
};
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
pub use permissions::{
    AskedBy, CaptureNeed, NeedState, allow as allow_permission, on_missing,
    restart as restart_for_permission, state_of as permission_state,
};
#[cfg(target_os = "macos")]
pub use permissions::{report_screenshots as report_screenshot_permission, report_text_permission};
pub use replay::available as replay_available;
#[cfg(target_os = "macos")]
pub use routing::send_image;
pub use routing::{
    AutoSendBy, CaptureRoute, RouteAnswer, RouteDelivery, RouteDest, RuleMatch, SEND_HOLD,
    jev_available, recent_sessions,
};
#[cfg(target_os = "macos")]
pub use screen_access::*;
#[cfg(target_os = "macos")]
pub use sink::CaptureSink;
#[cfg(not(target_os = "macos"))]
pub use sink::ListenerTimeline;
pub use sink::{CaptureAudio, CaptureLease, CaptureSinkClosed};
use timeline::Timeline;
use words::ChosenTranscriber;

/// "While dictating" for a capture on Linux: a session on the shared audio
/// suppressor, composing with dictation and restoring when the last session
/// ends.
#[cfg(target_os = "linux")]
#[derive(Clone, Default)]
pub struct Environment;

#[cfg(target_os = "linux")]
type Quiet = crate::linux::audio_control::AudioSuppressor;

#[cfg(target_os = "linux")]
impl Environment {
    fn begin_capture(&self, behavior: crate::app_settings::RecordingAudioBehavior) -> Quiet {
        let quiet = Quiet::new(behavior);
        quiet.suppress();
        quiet
    }
}

/// "While dictating" for a capture on Windows: a session on the shared audio
/// suppressor, composing with dictation without preventing idle sleep.
#[cfg(target_os = "windows")]
#[derive(Clone, Default)]
pub struct Environment;

#[cfg(target_os = "windows")]
type Quiet = crate::windows::audio_control::AudioSuppressor;

#[cfg(target_os = "windows")]
impl Environment {
    fn begin_capture(&self, behavior: crate::app_settings::RecordingAudioBehavior) -> Quiet {
        let quiet = Quiet::new(behavior);
        quiet.suppress();
        quiet
    }
}

/// The sink's capacity in microphone chunks (about 10 ms each): seconds of
/// slack before a stalled collector starts dropping audio as a gap.
const SINK_CAPACITY: usize = 512;
const EVENT_CAPACITY: usize = 64;
const SAMPLE_RATE: u32 = 16_000;
/// A capture keeps at most this much audio; the rest is recorded as a gap.
/// It bounds disk use only: the audio streams to `audio.wav.partial`, never memory.
const MAX_CAPTURE: Duration = Duration::from_secs(8 * 60 * 60);
/// How long shutdown waits for capture threads, inside the quit deadline.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
/// The least grace a later shutdown join still gets after an earlier one used
/// the deadline, so a slow thread can't make the next join's warning a lie.
const RETENTION_GRACE: Duration = Duration::from_millis(250);
/// Captures being written at once: the one finishing plus those queued
/// behind it. A start beyond this is refused.
const MAX_FINISHING: usize = 2;
/// Tap events waiting for the `capture-input` thread; past this they drop.
const INPUT_CAPACITY: usize = 1_024;
/// A second press of the capture shortcut sooner than this after the start
/// is a bounce, not a stop.
pub const SHORTCUT_DEBOUNCE: Duration = Duration::from_millis(400);
/// Retention passes over the captures folder.
const RETENTION_FIRST: Duration = Duration::from_secs(90);
const RETENTION_EVERY: Duration = Duration::from_secs(60 * 60);
/// How often a recording capture's collector looks whether its screen source
/// gave up.
const SCREEN_CHECK: Duration = Duration::from_millis(100);
/// How long captures wait to try again after the host failed to start.
const START_RETRY: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// The engine, as Hex runs it.

/// What [`CaptureHost`] needs from an engine: Scrawl's in the app, and in
/// tests one that records no screen.
trait CaptureEngine: Send + Sync + 'static {
    /// Starts recording the screen into `start.bundle_dir`. Blocking: it
    /// finds the display and starts ScreenCaptureKit.
    fn start(&self, start: Start) -> anyhow::Result<Box<dyn Recording>>;

    /// What the engine records for `target`. Blocking: a window or area
    /// reads ScreenCaptureKit's window list.
    fn target(&self, target: CaptureTarget) -> anyhow::Result<Target> {
        use scrawl_capture::capture::{discover_target_at, list_selectable_windows, region_target};
        Ok(match target {
            CaptureTarget::Pointer => Target::ActiveDisplay,
            CaptureTarget::Display { at } => Target::Screen(discover_target_at(None, Some(at))),
            // Wayland lists no windows: the portal's own picker chooses one.
            #[cfg(target_os = "linux")]
            CaptureTarget::Window { .. } => Target::Screen(scrawl_capture::model::TargetInfo {
                mode: scrawl_capture::model::CaptureMode::Window,
                ..discover_target_at(None, None)
            }),
            #[cfg(not(target_os = "linux"))]
            CaptureTarget::Window { id } => Target::Screen(
                list_selectable_windows()
                    .into_iter()
                    .find(|window| window.window_id == Some(id))
                    .ok_or_else(|| anyhow::anyhow!("the window closed"))?,
            ),
            CaptureTarget::Area {
                rect: [x, y, width, height],
            } => Target::Screen(region_target(
                x,
                y,
                width,
                height,
                &list_selectable_windows(),
            )),
            CaptureTarget::Phone => Target::Phone {
                device: None,
                name: None,
            },
        })
    }

    /// The names of the cabled iPhones. Blocking: it runs `scrawl-helper
    /// devices`, which reads the USB registry and asks for no permission.
    fn phones(&self) -> anyhow::Result<Vec<String>> {
        Ok(scrawl_capture::helper::devices()?
            .into_iter()
            .map(|phone| phone.name)
            .collect())
    }
}

/// What a capture records.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CaptureTarget {
    /// The display under the pointer, cropped to what changes: the
    /// shortcut's.
    Pointer,
    /// The whole display holding this point, in global top-left points.
    Display { at: [f64; 2] },
    /// A window, by its `CGWindowID`
    /// (`scrawl_capture::capture::list_selectable_windows`).
    Window { id: u32 },
    /// A rect in global top-left points, kept to the display holding its
    /// centre.
    Area { rect: [f64; 4] },
    /// The first cabled iPhone ([`CaptureSnapshot::phone`]), mirrored in a
    /// window while it records. The narration is Hex's microphone timeline,
    /// as for the screen; the mirror opens no microphone.
    Phone,
}

impl CaptureTarget {
    pub fn kind(self) -> TargetKind {
        match self {
            Self::Pointer => TargetKind::Pointer,
            Self::Display { .. } => TargetKind::Display,
            Self::Window { .. } => TargetKind::Window,
            Self::Area { .. } => TargetKind::Area,
            Self::Phone => TargetKind::Phone,
        }
    }
}

/// What a recording capture was started on: only the shortcut's
/// (`Pointer`) shows the capsule's switch chips.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetKind {
    Pointer,
    Display,
    Window,
    Area,
    Phone,
}

/// What the capture capsule asks of the host, through
/// `RecognitionControl::CaptureCommand`.
#[derive(Clone, Debug, PartialEq)]
pub enum CaptureCommand {
    /// Starts a capture on the picker's pick; nothing while one records.
    Start(CaptureTarget),
    /// Starts an Annotate capture triggered by holding Shift in Labs › Unified capture.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    StartShift(CaptureTarget),
    /// A screen recording: delivered to the screenshots card on macOS or
    /// `portable_delivery::written` elsewhere, never copied or routed.
    Clip(CaptureTarget),
    /// Looks for a cabled iPhone off the listener's thread ([`CaptureSnapshot::phone`]).
    FindPhone,
    /// Drops the recording capture and removes its bundle without settling.
    Discard,
    /// Drops the recording capture and starts `target` atomically.
    Switch(CaptureTarget),
    /// Sends `snapshot().last` to `to` (taking back any prior send); `always` saves a rule.
    Send { to: String, always: bool },
    /// Saves a routing rule chosen from the post-send `Always…` configurator.
    SaveRule(scrawl_capture::RuleKind, String, String),
    /// Takes back the newest capture's send: one OpenCode took is
    /// withdrawn unless the session already acted on it.
    Undo,
    /// The pointer is on the capsule (`true`) or left it: a rule's send
    /// still waiting out its Undo window pauses while it is there.
    Hold(bool),
    /// Copies the capsule's written capture to the clipboard again after a
    /// failed initial copy.
    Copy(PathBuf),
    /// Pastes the capsule's written capture, never a later completion.
    Paste(PathBuf),
    /// Opens the newest written capture's contact sheet: Hex has no review
    /// window, and opening the bundle could launch Scrawl.app, which takes
    /// captures over.
    Inspect,
    /// A v15 Screenshots recording HUD command; every command receives a
    /// terminal [`crate::rune_ui::capture_capsule::hud::contract::HudAck`]
    /// through the HUD bridge.
    #[cfg(all(target_os = "macos", hex_capture))]
    Hud(crate::rune_ui::capture_capsule::hud::contract::HudCommand),
}

/// A started capture.
trait Recording: Send {
    /// Preparation belongs to this recording, never to a later foreground app.
    fn route_context(&self) -> Option<scrawl_capture::capture::RouteContext> {
        None
    }
    /// Stops recording and removes the bundle.
    fn cancel(self: Box<Self>);
    /// Stops recording the screen, its windows, and input now, keeping what
    /// was recorded for [`Sealed::finish`].
    fn stop(self: Box<Self>) -> Box<dyn Sealed>;
    /// Where the host's pointer and key input goes while it records.
    fn input(&self) -> Option<InputSink> {
        None
    }
    /// Why its screen source gave up before the stop (Linux: the portal's
    /// picker was cancelled), if it did: the capture then fails.
    fn failure(&self) -> Option<String> {
        None
    }
}

/// A stopped capture, waiting to be written.
trait Sealed: Send {
    /// A capture-local transcriber, preserving work done before Stop.
    fn set_transcriber(&mut self, _transcriber: Arc<dyn Transcriber>) {}
    /// Removes the bundle.
    fn cancel(self: Box<Self>);
    /// Blocking: transcribes `audio`, picks keyframes, and writes the
    /// bundle. `None` (a recording with no microphone) keeps no audio and
    /// transcribes nothing.
    fn finish(self: Box<Self>, audio: Option<RecordedAudio>) -> anyhow::Result<Written>;
    /// The apps in front when it stopped, for routing; `None` when it isn't
    /// routed.
    fn route_context(&self) -> Option<scrawl_capture::capture::RouteContext> {
        None
    }
}

/// What a written capture reports.
struct Written {
    words: usize,
    /// Spans of its audio that went missing.
    gaps: usize,
    /// Where its audio stops, when Hex had to stop keeping it.
    audio_stopped_at_ms: Option<u64>,
    /// Why it has no transcript, if it has none.
    missing_transcript: Option<String>,
    /// The clip's transcript is still being transcribed in the background.
    transcript_pending: bool,
    /// The clip's transcription still running after its manifest was published.
    deferred_transcript: Option<scrawl_capture::pipeline::DeferredTranscript>,
}

/// Scrawl's engine with nothing machine-wide: no ingest server (port
/// 47777), delivery retries, or global shortcuts. Hex never calls
/// `install_shared_resources`.
fn scrawl_engine(
    events: SyncSender<Event>,
    transcriber: Arc<dyn Transcriber>,
) -> scrawl_capture::capture::Engine {
    scrawl_capture::capture::Engine::new(Arc::new(HexHost { events }), Arc::new(HexConfig))
        .with_resources(SharedResources::none())
        .with_transcriber(transcriber)
}

/// How a capture's movie is made: a Screenshots recording is for people, so
/// it's HEVC at the size, frame rate, and quality Labs › Screenshots asks
/// for; an Annotate capture's stays sized for agents.
/// Whether a Screenshots recording holds "While dictating": not while it
/// records the computer's sound, which that would silence, nor with no
/// microphone, when there's no voice to clear the way for.
fn wants_quiet(system_audio: bool, microphone: &microphone::Choice) -> bool {
    !system_audio && !matches!(microphone, microphone::Choice::Silent)
}

fn movie_for(clip: bool, screenshots: &crate::app_settings::ScreenshotSettings) -> MovieQuality {
    if clip {
        MovieQuality::Full(screenshots.movie_size())
    } else {
        MovieQuality::Compact
    }
}

/// What the capture asks for: `target`, on the clock the dictation timeline
/// shares, with Hex's audio and Hex's folder, its movie made as `movie` says.
fn start_request(
    t0: CaptureInstant,
    bundle: PathBuf,
    target: Target,
    movie: MovieQuality,
    clip: bool,
) -> Start {
    // Only a screen goes through the portal's remembered output; a window is
    // picked each time and an iPhone never asks.
    let screen = match &target {
        Target::ActiveDisplay => true,
        Target::Screen(info) => info.mode != scrawl_capture::model::CaptureMode::Window,
        Target::Phone { .. } => false,
    };
    let portal_token = if screen {
        portal_token()
    } else {
        scrawl_capture::capture::PortalToken::None
    };
    Start {
        t0_boot_ns: t0.as_nanos(),
        target,
        bundle_dir: Some(bundle),
        audio: AudioIn::External,
        window_log: !clip,
        note: None,
        movie,
        portal_token,
        clip,
    }
}

/// Where a screen capture's ScreenCast restore token goes, read at each
/// start: the one file, or, with Labs › Record the screen under the pointer
/// on Wayland, the file for the output under the pointer.
#[cfg(target_os = "linux")]
fn portal_token() -> scrawl_capture::capture::PortalToken {
    use scrawl_capture::capture::{OutputBounds, PortalToken};
    let Ok(support) = crate::app_paths::support_dir() else {
        return PortalToken::None;
    };
    let single = support.join("screencast-token");
    // X11 reads the screen itself and a window goes through the portal's
    // picker each time: only a Wayland screen has a remembered output.
    if !crate::labs::annotate_pointer_screen() || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return PortalToken::File(single);
    }
    let Some(pointer) = crate::linux::pointer_output::under_pointer() else {
        tracing::info!(
            "the pointer's output is unknown; the screen-cast portal keeps its one remembered screen"
        );
        return PortalToken::File(single);
    };
    let outputs = crate::linux::output::list()
        .into_iter()
        .map(|output| OutputBounds {
            name: output.name,
            position: output.position,
            size: output.size,
        })
        .collect();
    PortalToken::PerOutput {
        dir: support,
        pointer,
        outputs,
    }
}

#[cfg(not(target_os = "linux"))]
fn portal_token() -> scrawl_capture::capture::PortalToken {
    scrawl_capture::capture::PortalToken::None
}

/// Forwards events to a bounded channel (the `capture-events` thread logs
/// them) and logs through tracing. Never blocks: a full channel drops the
/// event. `Engine::new` also makes it the crate's process-wide log sink, so
/// the engine's own log lines arrive here once, never in Scrawl's log file.
struct HexHost {
    events: SyncSender<Event>,
}

impl Host for HexHost {
    fn emit(&self, event: Event) {
        if let Err(TrySendError::Full(event)) = self.events.try_send(event) {
            tracing::warn!(?event, "capture event queue is full; dropping an event");
        }
    }

    fn log(&self, line: &str) {
        tracing::info!("{line}");
    }

    fn metric(&self, name: &str, ms: f64) {
        tracing::debug!(target: "hex::capture", name, ms, "capture metric");
    }

    fn own_windows(&self) -> OwnWindows {
        own_windows_of(
            &OWN_WINDOWS
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }
}

/// The engine's settings, from Hex rather than `~/.config/scrawl`. The
/// captures folder, retention, and transcriber are Hex's `capture.*`
/// settings, applied by [`CaptureHost`]; the rest are Scrawl's defaults,
/// chosen here: auto-crop on (it applies to display captures), and the
/// `agentContext` summary format off.
struct HexConfig;

impl ConfigSource for HexConfig {
    fn engine_config(&self) -> anyhow::Result<EngineConfig> {
        Ok(hex_engine_config())
    }
}

fn hex_engine_config() -> EngineConfig {
    let mut config = EngineConfig::default();
    config.captures_dir = Some(
        crate::app_settings::capture_settings()
            .captures_dir()
            .to_string_lossy()
            .into_owned(),
    );
    config.autocrop = Some(serde_json::Value::Bool(true));
    config
        .experiments
        .insert(scrawl_capture::handoff::AGENT_CONTEXT.into(), false);
    config
}

/// The listener's dictation engine, for the one capture engine's
/// transcriber; replaced when a listener starts captures.
static DICTATION_ENGINE: Mutex<Option<Weak<TranscriptionEngine>>> = Mutex::new(None);

/// Points captures at the listener's new engine after a model change.
pub fn use_engine(engine: &Arc<TranscriptionEngine>) {
    *DICTATION_ENGINE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(Arc::downgrade(engine));
}

/// The process's one capture engine (it keeps process-global state), made
/// the first time captures turn on.
fn shared_engine(
    dictation: Option<&Arc<TranscriptionEngine>>,
) -> Result<Arc<scrawl_capture::capture::Engine>> {
    scrawl_capture::capture::set_clock(|| CaptureInstant::now().as_nanos());
    static ENGINE: Mutex<Option<Arc<scrawl_capture::capture::Engine>>> = Mutex::new(None);
    *DICTATION_ENGINE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = dictation.map(Arc::downgrade);
    let mut engine = ENGINE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(engine) = &*engine {
        return Ok(engine.clone());
    }
    let (events, received) = mpsc::sync_channel(EVENT_CAPACITY);
    thread::Builder::new()
        .name("capture-events".into())
        .spawn(move || log_events(received))?;
    let made = Arc::new(scrawl_engine(events, ChosenTranscriber::arc()));
    *engine = Some(made.clone());
    Ok(made)
}

mod controller;
mod finish;
mod input;
mod lifecycle;
pub use finish::*;
use finish::{corrected_words, join_by, log_events, new_bundle_dir, remove_bundle, word_lag};
use input::LiveInput;
#[cfg(test)]
use input::recording_toggle_control;
pub use input::*;
#[cfg(target_os = "macos")]
pub use lifecycle::quit_scrawl;
pub use lifecycle::scrawl_running;
use lifecycle::watch_scrawl;

// ---------------------------------------------------------------------------
// The controller.

/// Where a capture's audio comes from: the dictation timeline.
pub trait AudioTimeline {
    fn open_sink(
        &self,
        sink: SyncSender<CaptureAudio>,
        since: CaptureInstant,
    ) -> Result<CaptureLease>;
    fn close_sink(
        &self,
        lease: CaptureLease,
        through: CaptureInstant,
    ) -> Result<Option<CaptureSinkClosed>>;
    /// The microphone the timeline records from, when it has one open.
    fn device_name(&self) -> Option<String> {
        None
    }
}

#[cfg(target_os = "macos")]
impl AudioTimeline for DictationAudio {
    fn open_sink(
        &self,
        sink: SyncSender<CaptureAudio>,
        since: CaptureInstant,
    ) -> Result<CaptureLease> {
        self.open_capture_sink(sink, since, false)
    }

    fn close_sink(
        &self,
        lease: CaptureLease,
        through: CaptureInstant,
    ) -> Result<Option<CaptureSinkClosed>> {
        self.close_capture_sink(lease, through)
    }

    /// Only while its stream is open: a closed one's last name may not be
    /// the input it opens next.
    fn device_name(&self) -> Option<String> {
        self.is_open()
            .then(|| DictationAudio::device_name(self))
            .filter(|name| !name.is_empty())
    }
}

/// How the host ends the recording capture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum End {
    /// Written in the background.
    Finish,
    /// Removed, settling as cancelled.
    Cancel,
    /// Removed without a trace, for another target ([`CaptureCommand::Discard`]).
    Discard,
}

/// How a capture's collector ends.
enum Seal {
    Finish {
        through: CaptureInstant,
        closed: Option<CaptureSinkClosed>,
        hud: Option<hud::HudPendingEnd>,
    },
    Cancel {
        hud: Option<hud::HudPendingEnd>,
    },
}

impl Seal {
    fn into_hud(self) -> Option<hud::HudPendingEnd> {
        match self {
            Self::Finish { hud, .. } | Self::Cancel { hud } => hud,
        }
    }
}

struct Active {
    bundle: PathBuf,
    t0: CaptureInstant,
    target: TargetKind,
    seal: SyncSender<Seal>,
    collector: JoinHandle<()>,
    words_cancel: transcribe_cpp::CancelToken,
    /// "While dictating", held until the capture stops.
    quiet: Option<Quiet>,
    /// A Screenshots recording ([`CaptureCommand::Clip`]).
    clip: bool,
    /// Where its microphone audio comes from.
    microphone: microphone::Microphone,
}

/// A stopped capture and its audio, waiting for the finisher.
struct FinishJob {
    bundle: PathBuf,
    capture: Box<dyn Sealed>,
    audio: Option<RecordedAudio>,
    /// What the router saw when it stopped, handed over once the job was
    /// queued; the sender is dropped without one when captures aren't sent.
    look: Receiver<routing::Look>,
    /// HUD effects data to validate into `effects.json` before delivery.
    hud_finish: Option<hud::HudFinish>,
}

/// The `hex capture` controller, owned by the listener beside its
/// `DictationAudio`. The recording capture gets a `capture-audio` thread
/// that starts the engine (off the listener's thread) and collects its
/// audio, and stops recording the screen the moment the capture is sealed;
/// one `capture-finish` thread then writes stopped captures one at a time.
/// One capture records at a time.
pub struct CaptureHost {
    engine: Arc<dyn CaptureEngine>,
    /// The folder for new captures; `None` reads `capture.folder` at each
    /// start.
    captures_dir: Option<PathBuf>,
    active: Option<Active>,
    /// The recording capture's input, once its engine started.
    input: LiveInput,
    retention: Option<(SyncSender<()>, JoinHandle<()>)>,
    outcomes: SharedOutcomes,
    finisher: Option<(SyncSender<FinishJob>, JoinHandle<()>)>,
    /// Which features may start or steer a capture.
    features: Features,
    /// The `capture-route` thread, only while Annotate is on.
    routes: Option<routing::Routes>,
    /// The live routing sender shared with `capture-finish`; `None` while
    /// Annotate is off, so recording-only hosts never route.
    route_jobs: Arc<Mutex<Option<SyncSender<routing::Job>>>>,
    /// Collectors of ended captures, until they exit.
    ended: Vec<JoinHandle<()>>,
    /// A `capture-phone` thread is looking for an iPhone.
    looking: Arc<AtomicBool>,
    /// Mutes or pauses other audio while a capture records; `None` (a
    /// replay) leaves it alone.
    environment: Option<Environment>,
    replay: replay::Controller,
    /// v15 Screenshots recording HUD take, preview, and worker handles.
    #[cfg(all(target_os = "macos", hex_capture))]
    hud: hud::Engine,
    /// Tests pin the policy; captures otherwise follow "While dictating".
    #[cfg(test)]
    audio_behavior: Option<crate::app_settings::RecordingAudioBehavior>,
}

pub use capsule_keys::{
    CapsuleKey, CapsuleKeyGrab, CapsuleKeys, EditKey, TextStep, capsule_key, picking, suggesting,
    take_keys,
};
// Only the macOS/Windows key taps read these.
#[cfg_attr(target_os = "linux", allow(unused_imports))]
pub use capsule_keys::{list_open, popover_open};
// The Windows hook is the only reader of `takes_text`.
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
pub use capsule_keys::takes_text;
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
pub use capsule_keys::{ListTap, list_key, wants_escape};

// The key grab and its state live in `capsule_keys`.

#[cfg(test)]
mod tests {
    use super::*;
    use scrawl_capture::audio::{GapSpan, pcm16};
    use scrawl_capture::model::TranscriptData;

    /// A pen release on the `capture-input` thread ends its stroke while
    /// that thread holds the input target's lock; reading the ink must not
    /// take that lock again (#572: Windows hung on the first stroke).
    #[test]
    fn ending_a_stroke_while_the_input_target_is_locked_does_not_deadlock() {
        let live = LiveInput::shared().expect("the capture-input thread starts");
        let (done, finished) = mpsc::channel();
        let held = thread::spawn(move || {
            let _state = live.state();
            end_stroke();
            let _ = ink_source();
            let _ = done.send(());
        });
        assert!(
            finished.recv_timeout(Duration::from_secs(5)).is_ok(),
            "ending a stroke under the input lock deadlocked"
        );
        held.join().expect("the thread finishes");
    }

    /// The ink's target is the overlay's own space: the desktop's logical
    /// points on a Wayland layer surface, and the XWayland window's own
    /// points when GNOME has no layer-shell. #1995: a 1920x1200 screen at
    /// 125% reported 1536x960 from the portal, and ink stopped at 1536/1920
    /// of the screen.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_ink_target_is_the_overlay_s_own_space() {
        let layer = InkSpace {
            xwayland: false,
            viewport: None,
        };
        let xwayland = |viewport| InkSpace {
            xwayland: true,
            viewport,
        };
        // GNOME scaling XWayland natively: the overlay is the screen's
        // 1920x1200 pixels at Xft's 1, and the portal's 1536x960 is the
        // desktop's logical layout, which it must not use.
        assert_eq!(
            ink_points(
                (1920, 1200),
                1.0,
                Some((1536.0, 960.0)),
                xwayland(Some([1920.0, 1200.0])),
            ),
            [1920.0, 1200.0]
        );
        // GNOME scaling XWayland traditionally: the X root, and the overlay,
        // is the logical 1536x960 at Xft's 1 while the stream is still the
        // screen's 1920x1200 pixels, so the pixels over that scale would
        // confine every stroke to 80% of the screen.
        assert_eq!(
            ink_points(
                (1920, 1200),
                1.0,
                Some((1536.0, 960.0)),
                xwayland(Some([1536.0, 960.0])),
            ),
            [1536.0, 960.0]
        );
        // Before the view has laid the overlay out: the pixels over its
        // scale.
        assert_eq!(
            ink_points((1920, 1200), 1.0, Some((1536.0, 960.0)), xwayland(None)),
            [1920.0, 1200.0]
        );
        // A Wayland layer surface lays out in the desktop's logical points,
        // where a fractional scale's rounded-up buffer scale (2) is not the
        // space (1.5 gives 1707x960).
        assert_eq!(
            ink_points((2560, 1440), 2.0, Some((1707.0, 960.0)), layer),
            [1707.0, 960.0]
        );
        // No portal size (X11, or a portal that reports pixels): the pixels
        // still give the overlay's points.
        assert_eq!(ink_points((1920, 1080), 1.0, None, layer), [1920.0, 1080.0]);
    }

    /// The capsule is one 640×424 panel above everything, but only its pill
    /// takes clicks: a click elsewhere on the panel, or under the
    /// full-screen ink overlay, is a click on the app beneath, while one on
    /// the pill is Hex's and never reaches the engine.
    #[test]
    fn only_the_capsules_pill_and_not_its_panel_takes_clicks() {
        use scrawl_capture::windows::RawWindow;
        let own = std::process::id() as i32;
        let window = |id, pid, bounds, layer| RawWindow {
            id,
            pid,
            owner: String::new(),
            title: String::new(),
            bounds,
            layer,
            alpha: 1.0,
        };
        let (ink, capsule, app, dim) = (11, 12, 13, 14);
        let windows = [
            window(ink, own, [0.0, 0.0, 1728.0, 1117.0], 26),
            window(capsule, own, [544.0, 0.0, 640.0, 424.0], 27),
            window(dim, own, [0.0, 0.0, 1728.0, 1117.0], 26),
            window(app, own + 1, [0.0, 0.0, 1728.0, 1117.0], 0),
        ];
        let mut dims = [None; own_windows::DIM_WINDOWS];
        dims[0] = Some(dim);
        let roles = own_windows::OwnWindowIds {
            capsule: Some(capsule),
            ink: Some(ink),
            picker: None,
            history: None,
            dims,
        };
        let OwnWindows {
            excluded,
            passthrough,
            ..
        } = own_windows_of(&roles);
        assert_eq!(excluded, [capsule, ink, dim]);
        let engine_says_hex = |x, y| {
            scrawl_capture::capture::on_own_window(
                &windows,
                (x, y),
                &passthrough,
                &excluded,
                0,
                |_| false,
            )
        };
        let pill = [160.0, 14.0, 320.0, 44.0];
        let origin = panel_origin(&windows, capsule).unwrap();
        assert_eq!(origin, [544.0, 0.0]);
        let hex_takes = |x, y| on_pill(origin, pill, 1.0, x, y) || engine_says_hex(x, y);
        // At 150% DPI on Windows, origin and pointer are physical pixels while pill is logical points.
        assert!(on_pill(
            [100.0, 200.0],
            [10.0, 20.0, 100.0, 40.0],
            1.5,
            250.0,
            280.0
        ));
        assert!(!on_pill(
            [100.0, 200.0],
            [10.0, 20.0, 100.0, 40.0],
            1.5,
            270.0,
            280.0
        ));

        assert!(hex_takes(864.0, 36.0), "the pill");
        assert!(!hex_takes(600.0, 300.0), "the panel's empty part");
        assert!(!hex_takes(864.0, 100.0), "just under the pill");
        assert!(
            !hex_takes(1500.0, 900.0),
            "under the ink overlay and a recording's dim only"
        );
        assert_eq!(panel_origin(&windows, 99), None, "a panel not on screen");
    }

    /// On Windows a target's frame is in global pixels; an overlay over it
    /// goes on its display, in that display's points from its top-left. A
    /// 2560×1600 display at 125% left of a 100% primary is 2048×1280 points,
    /// never the 2560×1600 the primary's scale would make it.
    #[test]
    fn an_overlay_covers_its_target_in_its_own_displays_points() {
        let secondary = DisplaySpace {
            target: rune::DisplayTarget::Native(rune::NativeDisplayId::Windows(7)),
            origin: [-2560.0, 548.0],
            scale: 1.25,
        };
        assert_eq!(
            secondary.local_points([-2560.0, 548.0, 2560.0, 1600.0]),
            [0.0, 0.0, 2048.0, 1280.0]
        );
        assert_eq!(
            secondary.local_points([-1280.0, 1348.0, 640.0, 400.0]),
            [1024.0, 640.0, 512.0, 320.0]
        );
        // The primary display's top-left is the global origin.
        assert_eq!(
            DisplaySpace::default().local_points([100.0, 50.0, 800.0, 600.0]),
            [100.0, 50.0, 800.0, 600.0]
        );
    }

    fn t(ms: u64) -> CaptureInstant {
        CaptureInstant::from_nanos(90_000_000_000 + ms * 1_000_000)
    }

    pub(super) fn temp_dir(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hex-capture-{name}-{unique}"))
    }

    /// A temp `audio.wav` in its own folder, with the folder made.
    fn temp_wav(name: &str) -> PathBuf {
        let dir = temp_dir(name);
        fs::create_dir_all(&dir).unwrap();
        dir.join("audio.wav")
    }

    fn wav_samples(path: &Path) -> Vec<i16> {
        let mut reader = hound::WavReader::open(path).unwrap();
        assert_eq!(reader.spec().sample_rate, 16_000);
        assert_eq!(reader.spec().channels, 1);
        assert_eq!(reader.spec().bits_per_sample, 16);
        reader
            .samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    /// The samples a finished timeline's build publishes: the partial takes its
    /// final name when the build journals the capture, not when it stops.
    fn published_wav(audio: &mut RecordedAudio, path: &Path) -> Vec<i16> {
        assert!(audio.is_on_disk());
        assert!(audio.publish_audio(path.parent().unwrap()));
        wav_samples(path)
    }

    fn remove_wav(path: &Path) {
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_screenshots_recording_follows_its_settings_and_a_capture_stays_compact() {
        use crate::app_settings::RecordingCodec;
        use crate::app_settings::{MaxResolution, RecordingQuality, ScreenshotSettings};
        use scrawl_capture::capture::{MovieCodec, MovieSize};
        let defaults = ScreenshotSettings::default();
        // Retina pixels at 60 fps in H.264, which plays wherever it is dropped.
        assert_eq!(
            movie_for(true, &defaults),
            MovieQuality::Full(MovieSize {
                one_x: false,
                long_edge: None,
                fps: 60,
                quality: 70,
                codec: MovieCodec::H264,
                system_audio: false,
            })
        );
        let full = ScreenshotSettings {
            scale_to_1x: true,
            max_resolution: MaxResolution::P1080,
            frame_rate: 30,
            quality: RecordingQuality::Low,
            record_codec: RecordingCodec::Hevc,
            ..defaults.clone()
        };
        assert_eq!(
            movie_for(true, &full),
            MovieQuality::Full(MovieSize {
                one_x: true,
                long_edge: Some(1920),
                fps: 30,
                quality: 30,
                codec: MovieCodec::Hevc,
                system_audio: false,
            })
        );
        assert_eq!(movie_for(false, &full), MovieQuality::Compact);
        let t0 = CaptureInstant::now();
        let start = start_request(
            t0,
            PathBuf::new(),
            Target::ActiveDisplay,
            MovieQuality::Compact,
            false,
        );
        assert_eq!(start.movie, MovieQuality::Compact);
    }

    #[test]
    fn the_timeline_resamples_pads_gaps_and_ends_at_the_stop() {
        let path = temp_wav("timeline");
        let mut timeline = Timeline::new(t(0), path.clone());
        // Audio starts 100 ms in (a cold microphone).
        let mut through = t(100);
        for _ in 0..50 {
            through = through + Duration::from_millis(10);
            timeline.push(&[0.5; 480], 48_000, through);
        }
        // 300 ms dropped, then audio again.
        timeline.gap(through, through + Duration::from_millis(300));
        through = through + Duration::from_millis(300);
        for _ in 0..50 {
            through = through + Duration::from_millis(10);
            timeline.push(&[0.5; 160], 16_000, through);
        }
        let mut audio = timeline.finish(
            through.checked_sub(Duration::from_millis(100)).unwrap(),
            None,
        );
        assert_eq!(audio.sample_rate, 16_000);
        assert_eq!(audio.start_offset_ms, 100);
        assert!(audio.samples.is_empty() && audio.is_on_disk());
        assert_eq!(
            audio.gaps,
            [GapSpan {
                start_ms: 600,
                end_ms: 900
            }]
        );
        // 500 + 300 + 500 ms of audio, cut 100 ms before the last chunk.
        assert_eq!(audio.duration_ms(), 100 + 1_200);
        assert_eq!(audio.sample_count(), 1_200 * 16);
        // A stopped capture keeps its partial name until its build journals it.
        assert!(!path.exists(), "audio.wav waits for the journal");
        let samples = published_wav(&mut audio, &path);
        assert_eq!(samples.len(), 100 * 16 + 1_200 * 16);
        // The WAV keeps the leading 100 ms and the 300 ms gap as silence.
        assert!(samples[..1_600].iter().all(|&sample| sample == 0));
        assert!(
            !path
                .with_file_name(scrawl_capture::recover::PARTIAL_AUDIO)
                .exists(),
            "the streamed file is renamed, never left partial"
        );
        assert!(
            samples[1_600 + 8_000..1_600 + 8_000 + 4_800]
                .iter()
                .all(|&sample| sample == 0)
        );
        assert!(
            samples[1_600..9_600].iter().any(|&sample| sample != 0),
            "the resampled first 500 ms is written"
        );
        assert!(
            samples[14_400..].iter().all(|&sample| sample == pcm16(0.5)),
            "the 16 kHz tail is written exactly"
        );
        remove_wav(&path);
    }

    #[test]
    fn a_pending_gap_and_a_stalled_tail_come_back_from_the_closed_sink() {
        let path = temp_wav("pending");
        let mut timeline = Timeline::new(t(0), path.clone());
        timeline.push(&[0.5; 1_600], 16_000, t(100));
        let mut audio = timeline.finish(
            t(600),
            Some(CaptureSinkClosed {
                pending_gap: Some((t(100), t(300))),
                accounted_through: t(300),
            }),
        );
        assert_eq!(
            audio.gaps,
            [
                GapSpan {
                    start_ms: 100,
                    end_ms: 300
                },
                GapSpan {
                    start_ms: 300,
                    end_ms: 600
                }
            ]
        );
        assert_eq!(audio.sample_count(), 9_600);
        assert_eq!(published_wav(&mut audio, &path).len(), 9_600);
        remove_wav(&path);
    }

    #[test]
    fn a_gap_is_digital_silence_where_it_happened() {
        let path = temp_wav("gap");
        let mut timeline = Timeline::new(t(0), path.clone());
        timeline.push(&[0.5; 1_600], 16_000, t(100));
        timeline.gap(t(100), t(400));
        timeline.push(&[0.5; 1_600], 16_000, t(500));
        let mut audio = timeline.finish(t(500), None);
        assert_eq!(
            audio.gaps,
            [GapSpan {
                start_ms: 100,
                end_ms: 400
            }]
        );
        let samples = published_wav(&mut audio, &path);
        assert_eq!(samples.len(), 8_000);
        assert!(samples[..1_600].iter().all(|&sample| sample == pcm16(0.5)));
        assert!(samples[1_600..6_400].iter().all(|&sample| sample == 0));
        assert!(samples[6_400..].iter().all(|&sample| sample == pcm16(0.5)));
        remove_wav(&path);
    }

    #[test]
    fn a_capture_longer_than_twenty_minutes_keeps_all_of_its_audio() {
        let path = temp_wav("long");
        let mut timeline = Timeline::new(t(0), path.clone());
        // 21 minutes in 5 s chunks, the way the sink delivers them.
        let chunk = vec![0.25_f32; 5 * 16_000];
        let mut through = t(0);
        for _ in 0..(21 * 60 / 5) {
            through = through + Duration::from_secs(5);
            timeline.push(&chunk, 16_000, through);
        }
        let mut audio = timeline.finish(through, None);
        let expected = 21 * 60 * 16_000;
        assert_eq!(audio.sample_count(), expected);
        assert!(audio.is_on_disk() && audio.samples.is_empty());
        assert!(audio.gaps.is_empty());
        assert_eq!(audio.audio_stopped_at_ms(), None);
        assert_eq!(published_wav(&mut audio, &path).len(), expected);
        remove_wav(&path);
    }

    #[derive(Default)]
    pub(super) struct FakeTimeline {
        open: Mutex<Option<SyncSender<CaptureAudio>>>,
        /// The end of the audio fed so far.
        fed: Mutex<Option<CaptureInstant>>,
        /// Runs at the start of the next `close_sink`.
        on_close: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl AudioTimeline for FakeTimeline {
        fn open_sink(
            &self,
            sink: SyncSender<CaptureAudio>,
            _since: CaptureInstant,
        ) -> Result<CaptureLease> {
            let mut open = self.open.lock().unwrap();
            assert!(open.is_none(), "one sink at a time");
            *open = Some(sink);
            Ok(CaptureLease::fresh())
        }

        fn close_sink(
            &self,
            _lease: CaptureLease,
            _through: CaptureInstant,
        ) -> Result<Option<CaptureSinkClosed>> {
            let on_close = self.on_close.lock().unwrap().take();
            if let Some(on_close) = on_close {
                on_close();
            }
            let fed = self.fed.lock().unwrap().take();
            Ok(self.open.lock().unwrap().take().map(|_| CaptureSinkClosed {
                pending_gap: None,
                accounted_through: fed.unwrap_or(CaptureInstant::ZERO),
            }))
        }
    }

    impl FakeTimeline {
        pub(super) fn feed(&self, samples: usize, through: CaptureInstant) {
            *self.fed.lock().unwrap() = Some(through);
            let open = self.open.lock().unwrap();
            open.as_ref()
                .expect("a sink is open")
                .send(CaptureAudio::Samples {
                    samples: vec![0.25; samples],
                    sample_rate: 16_000,
                    captured_through: through,
                })
                .unwrap();
        }
    }

    pub(super) struct FakeTranscriber;

    impl Transcriber for FakeTranscriber {
        fn transcribe(&self, audio: &RecordedAudio) -> anyhow::Result<Option<TranscriptData>> {
            assert_eq!(audio.sample_rate, 16_000);
            // Word times are from `samples[0]`; a streamed capture's file
            // starts with its own leading silence, so the words move with it.
            let lead_ms = audio
                .samples
                .iter()
                .position(|sample| *sample != 0.0)
                .map_or(0, |lead| lead as u64 * 1_000 / u64::from(audio.sample_rate));
            Ok(Some(TranscriptData {
                source: "fake".into(),
                text: "hello there".into(),
                words: vec![
                    WordTiming {
                        t0: lead_ms,
                        t1: lead_ms + 200,
                        text: "hello".into(),
                    },
                    WordTiming {
                        t0: lead_ms + 250,
                        t1: lead_ms + 500,
                        text: "there".into(),
                    },
                ],
                ..TranscriptData::default()
            }))
        }
    }

    /// Scrawl's engine minus the screen: it writes the bundle with Scrawl's
    /// own writer from the audio Hex hands it and no frames.
    pub(super) struct FakeEngine {
        transcriber: Arc<dyn Transcriber>,
        pub(super) starts: Mutex<Vec<Start>>,
        steps: Steps,
        refuse: bool,
        phones: Vec<String>,
    }

    /// What each capture did, in order: `stop`, then `finish` once its
    /// write begins.
    type Steps = Arc<Mutex<Vec<(&'static str, PathBuf)>>>;

    impl FakeEngine {
        pub(super) fn new(transcriber: Arc<dyn Transcriber>) -> Arc<Self> {
            Arc::new(Self {
                transcriber,
                starts: Mutex::default(),
                steps: Steps::default(),
                refuse: false,
                phones: Vec::new(),
            })
        }
    }

    impl CaptureEngine for FakeEngine {
        fn start(&self, start: Start) -> anyhow::Result<Box<dyn Recording>> {
            self.starts.lock().unwrap().push(start.clone());
            if self.refuse {
                anyhow::bail!("no screen to record");
            }
            Ok(Box::new(FakeRecording {
                dir: start.bundle_dir.unwrap(),
                transcriber: self.transcriber.clone(),
                steps: self.steps.clone(),
            }))
        }

        /// No ScreenCaptureKit: window 0 has closed, and the rest record the
        /// display.
        fn target(&self, target: CaptureTarget) -> anyhow::Result<Target> {
            match target {
                CaptureTarget::Window { id: 0 } => anyhow::bail!("the window closed"),
                CaptureTarget::Phone => Ok(Target::Phone {
                    device: None,
                    name: None,
                }),
                _ => Ok(Target::ActiveDisplay),
            }
        }

        /// No `scrawl-helper`.
        fn phones(&self) -> anyhow::Result<Vec<String>> {
            Ok(self.phones.clone())
        }
    }

    struct FakeRecording {
        dir: PathBuf,
        transcriber: Arc<dyn Transcriber>,
        steps: Steps,
    }

    impl Recording for FakeRecording {
        fn cancel(self: Box<Self>) {
            fs::remove_dir_all(&self.dir).unwrap();
        }

        fn stop(self: Box<Self>) -> Box<dyn Sealed> {
            self.steps.lock().unwrap().push(("stop", self.dir.clone()));
            self
        }
    }

    impl Sealed for FakeRecording {
        fn cancel(self: Box<Self>) {
            fs::remove_dir_all(&self.dir).unwrap();
        }

        fn finish(self: Box<Self>, audio: Option<RecordedAudio>) -> anyhow::Result<Written> {
            use scrawl_capture::model::{CaptureMode, TargetFrame, TargetInfo};
            let audio =
                audio.unwrap_or_else(|| RecordedAudio::new(Vec::new(), SAMPLE_RATE, 0, Vec::new()));
            self.steps
                .lock()
                .unwrap()
                .push(("finish", self.dir.clone()));
            let duration_ms = audio.duration_ms();
            let gaps = audio.gaps.len();
            let target = TargetInfo {
                mode: CaptureMode::Window,
                app: None,
                bundle_id: None,
                window_title: None,
                window_id: None,
                display_id: 0,
                frame: TargetFrame {
                    x: 0.0,
                    y: 0.0,
                    width: 800.0,
                    height: 600.0,
                    scale: 2.0,
                },
            };
            let recording = scrawl_capture::capture::ScreenRecording {
                frames: Vec::new(),
                video: None,
                duration_ms,
                no_screen: None,
            };
            let (_, bundle, _) = scrawl_capture::pipeline::finalize_capture_bundle_with_flags(
                &self.dir,
                target,
                recording,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Some(audio),
                None,
                Default::default(),
                Some(&*self.transcriber),
            )?;
            Ok(Written {
                words: scrawl_capture::transcribe::word_count(&bundle.transcript),
                gaps,
                audio_stopped_at_ms: None,
                missing_transcript: bundle.transcript.missing.map(|missing| missing.reason),
                transcript_pending: false,
                deferred_transcript: None,
            })
        }
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    pub(super) fn report(reply: ControlReply) -> ScrawlCaptureReport {
        match reply {
            ControlReply::ScrawlCapture(report) => *report,
            other => panic!("unexpected reply {other:?}"),
        }
    }

    pub(super) fn wait_for_last(
        host: &mut CaptureHost,
        audio: &FakeTimeline,
        bundle: &Path,
        idle: bool,
    ) -> crate::control::ScrawlCaptureOutcome {
        for _ in 0..1_000 {
            let status = report(host.control(ScrawlCaptureAction::Status, audio));
            if (!idle || status.finishing.is_empty())
                && let Some(last) = status.last
                && last.bundle == bundle
            {
                return last;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("the capture never finished");
    }

    #[test]
    fn controls_are_idempotent_and_stop_writes_a_hex_annotation() {
        let dir = temp_dir("control");
        let audio = FakeTimeline::default();
        let engine = FakeEngine::new(Arc::new(FakeTranscriber));
        let mut host = CaptureHost::with(engine.clone(), Some(dir.clone())).unwrap();

        let idle = report(host.control(ScrawlCaptureAction::Stop, &audio));
        assert!(!idle.changed && idle.bundle.is_none());
        // Paste and Inspect need a written capture.
        assert!(matches!(
            host.command(CaptureCommand::Inspect, &audio),
            ControlReply::Error { .. }
        ));
        assert!(!report(host.control(ScrawlCaptureAction::Cancel, &audio)).changed);

        let started = report(host.control(ScrawlCaptureAction::Start, &audio));
        assert!(started.changed);
        assert_eq!(started.state, ScrawlCaptureState::Recording);
        let bundle = started.bundle.unwrap();
        let again = report(host.control(ScrawlCaptureAction::Start, &audio));
        assert!(!again.changed);
        assert_eq!(again.bundle.as_ref(), Some(&bundle));
        let recording = lock(&host.outcomes).snapshot().recording.unwrap();
        assert_eq!(recording.bundle, bundle);

        // Half a second of audio arrives 300 ms after the start, as from a
        // cold microphone.
        let t0 = host.active.as_ref().unwrap().t0;
        audio.feed(8_000, t0 + Duration::from_millis(800));
        while CaptureInstant::now() < t0 + Duration::from_millis(820) {
            thread::sleep(Duration::from_millis(10));
        }
        let stopped = report(host.control(ScrawlCaptureAction::Stop, &audio));
        assert!(stopped.changed);
        assert_eq!(stopped.state, ScrawlCaptureState::Idle);
        assert_eq!(stopped.bundle.as_ref(), Some(&bundle));
        assert!(!report(host.control(ScrawlCaptureAction::Stop, &audio)).changed);

        let last = wait_for_last(&mut host, &audio, &bundle, true);
        assert_eq!(last.stage, "done");
        #[cfg(target_os = "macos")]
        assert_eq!(
            paste_source::Scope::new(&dir, Some(7)).rows(1, crate::history::now_ms())[0].2,
            "hello there"
        );
        assert_eq!(last.words, Some(2));
        let snapshot = lock(&host.outcomes).snapshot();
        assert!(snapshot.recording.is_none() && snapshot.finishing.is_empty());
        assert_eq!(snapshot.last.unwrap().stage, Stage::Done);
        for command in [
            CaptureCommand::Paste(bundle.clone()),
            CaptureCommand::Inspect,
        ] {
            assert!(report(host.command(command, &audio)).changed);
        }
        // The fake audio ends before the stop, so the tail may count as a gap.
        assert!(last.gaps.is_some());
        assert_eq!(last.missing_transcript, None);

        // Hex's audio, on Hex's clock, into Hex's folder; nothing else.
        let start = engine.starts.lock().unwrap()[0].clone();
        assert_eq!(start.audio, AudioIn::External);
        assert_eq!(start.movie, MovieQuality::Compact);
        assert!(matches!(start.target, Target::ActiveDisplay));
        assert_eq!(start.bundle_dir.as_ref(), Some(&bundle));
        assert_eq!(start.t0_boot_ns, t0.as_nanos());
        assert!(bundle.starts_with(&dir));

        // Scrawl's writer pads audio.wav to the capture's clock and moves
        // the words onto it.
        let wav = hound::WavReader::open(bundle.join("audio.wav")).unwrap();
        assert_eq!(wav.spec().sample_rate, 16_000);
        let leading = 300 * 16;
        let samples = wav
            .into_samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(samples.len() >= leading + 8_000);
        assert!(samples[..leading - 16].iter().all(|sample| *sample == 0));
        assert!(
            samples[leading + 160..leading + 7_800]
                .iter()
                .all(|sample| *sample != 0)
        );
        let package: serde_json::Value =
            serde_json::from_slice(&fs::read(bundle.join("annotation.json")).unwrap()).unwrap();
        assert_eq!(package["formatVersion"], 1);
        let manifest = &package["annotation"];
        let words = &manifest["transcript"]["words"];
        assert_eq!(manifest["transcript"]["text"], "hello there");
        assert_eq!(words[1]["text"], "there");
        assert_eq!(words[1]["t0"], 550);
        assert_eq!(manifest["audio"], "audio.wav");
        #[cfg(unix)]
        assert_eq!(mode(&dir), 0o700);
        #[cfg(unix)]
        assert_eq!(mode(&bundle), 0o700);
        #[cfg(unix)]
        for entry in fs::read_dir(&bundle).unwrap() {
            let entry = entry.unwrap();
            let expected = if entry.file_type().unwrap().is_dir() {
                0o700
            } else {
                0o600
            };
            assert_eq!(mode(&entry.path()), expected, "{}", entry.path().display());
        }

        // Cancel discards the bundle.
        let started = report(host.control(ScrawlCaptureAction::Start, &audio));
        let cancelled_bundle = started.bundle.unwrap();
        assert!(report(host.control(ScrawlCaptureAction::Cancel, &audio)).changed);
        assert!(!report(host.control(ScrawlCaptureAction::Cancel, &audio)).changed);
        let last = wait_for_last(&mut host, &audio, &cancelled_bundle, true);
        assert_eq!(last.stage, "cancelled");
        assert!(!cancelled_bundle.exists());
        assert!(bundle.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_engine_that_cannot_start_leaves_nothing_behind() {
        let dir = temp_dir("refused");
        let audio = FakeTimeline::default();
        let engine = Arc::new(FakeEngine {
            transcriber: Arc::new(FakeTranscriber),
            starts: Mutex::default(),
            steps: Steps::default(),
            refuse: true,
            phones: Vec::new(),
        });
        let mut host = CaptureHost::with(engine, Some(dir.clone())).unwrap();
        let bundle = report(host.control(ScrawlCaptureAction::Start, &audio))
            .bundle
            .unwrap();
        let last = wait_for_last(&mut host, &audio, &bundle, true);
        assert_eq!(last.stage, "failed");
        assert!(!bundle.exists());
        let status = report(host.control(ScrawlCaptureAction::Status, &audio));
        assert_eq!(status.state, ScrawlCaptureState::Idle);
        assert!(audio.open.lock().unwrap().is_none(), "the sink is closed");
        // The next start is a fresh capture.
        assert!(report(host.control(ScrawlCaptureAction::Start, &audio)).changed);
        host.shutdown(&audio);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A screen source that gives up after the engine started (GNOME's
    /// screen-share picker cancelled) fails the capture on its own, so it
    /// no longer counts as recording and dictation works again (#681).
    #[test]
    fn a_screen_source_that_gives_up_ends_the_capture() {
        struct GivesUp;
        impl CaptureEngine for GivesUp {
            fn start(&self, start: Start) -> anyhow::Result<Box<dyn Recording>> {
                Ok(Box::new(GaveUp {
                    dir: start.bundle_dir.unwrap(),
                }))
            }

            fn phones(&self) -> anyhow::Result<Vec<String>> {
                Ok(Vec::new())
            }
        }
        struct GaveUp {
            dir: PathBuf,
        }
        impl Recording for GaveUp {
            fn cancel(self: Box<Self>) {
                let _ = fs::remove_dir_all(&self.dir);
            }

            fn stop(self: Box<Self>) -> Box<dyn Sealed> {
                panic!("a capture whose screen gave up is never stopped")
            }

            fn failure(&self) -> Option<String> {
                Some("the screen share was cancelled".into())
            }
        }

        let dir = temp_dir("gave-up");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(Arc::new(GivesUp), Some(dir.clone())).unwrap();
        let bundle = report(host.control(ScrawlCaptureAction::Start, &audio))
            .bundle
            .unwrap();
        let last = wait_for_last(&mut host, &audio, &bundle, true);
        assert_eq!(last.stage, "failed");
        assert!(!bundle.exists());
        let mut recording = true;
        for _ in 0..500 {
            recording = host.recording_since(&audio).is_some();
            if !recording {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!recording, "the failed capture still counts as recording");
        assert!(audio.open.lock().unwrap().is_none(), "the sink is closed");
        host.shutdown(&audio);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_finisher_failure_reaches_the_capsule_with_its_reason() {
        use crate::rune_ui::capture_capsule::{
            feed::Follow,
            flow::{Failure, Input},
        };

        struct FinishFails;
        impl CaptureEngine for FinishFails {
            fn start(&self, start: Start) -> anyhow::Result<Box<dyn Recording>> {
                Ok(Box::new(FailOnFinish {
                    dir: start.bundle_dir.unwrap(),
                }))
            }

            fn phones(&self) -> anyhow::Result<Vec<String>> {
                Ok(Vec::new())
            }
        }
        struct FailOnFinish {
            dir: PathBuf,
        }
        impl Recording for FailOnFinish {
            fn cancel(self: Box<Self>) {
                let _ = fs::remove_dir_all(&self.dir);
            }

            fn stop(self: Box<Self>) -> Box<dyn Sealed> {
                self
            }
        }
        impl Sealed for FailOnFinish {
            fn cancel(self: Box<Self>) {
                let _ = fs::remove_dir_all(&self.dir);
            }

            fn finish(self: Box<Self>, _audio: Option<RecordedAudio>) -> anyhow::Result<Written> {
                anyhow::bail!("disk full while writing bundle")
            }
        }

        let dir = temp_dir("finish-fails");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(Arc::new(FinishFails), Some(dir.clone())).unwrap();
        let bundle = report(host.control(ScrawlCaptureAction::Start, &audio))
            .bundle
            .unwrap();
        lock(&host.outcomes).progress(&bundle, Stage::Recording);
        let mut follow = Follow::default();
        assert_eq!(
            follow.next(&lock(&host.outcomes).snapshot()),
            [Input::Stage(Stage::Recording)]
        );
        assert!(report(host.control(ScrawlCaptureAction::Stop, &audio)).changed);
        let last = wait_for_last(&mut host, &audio, &bundle, true);
        assert_eq!(last.stage, "failed");

        let snapshot = lock(&host.outcomes).snapshot();
        let settled = snapshot.last.as_ref().unwrap();
        assert_eq!(settled.bundle, bundle);
        assert_eq!(settled.stage, Stage::Failed);
        assert_eq!(
            settled.error.as_deref(),
            Some("disk full while writing bundle")
        );
        assert_eq!(
            follow.next(&snapshot),
            [Input::Failed(
                Failure::Save,
                Some("disk full while writing bundle".into()),
            )]
        );
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn scrawls_engine_claims_nothing_machine_wide() {
        let (events, _received) = mpsc::sync_channel(1);
        let engine = scrawl_engine(events, Arc::new(FakeTranscriber));
        assert_eq!(engine.resources(), SharedResources::none());
    }

    #[test]
    fn the_engine_config_comes_from_hex() {
        let config = HexConfig.engine_config().unwrap();
        assert_eq!(
            scrawl_capture::autocrop::Settings::from_engine_config(&config),
            Some(Default::default()),
            "display captures crop with Scrawl's defaults"
        );
        assert!(!config.experiment(scrawl_capture::handoff::AGENT_CONTEXT));
        assert_eq!(config.transcriber, None);
    }

    #[test]
    fn past_the_guard_the_file_stops_and_the_rest_is_one_gap() {
        let path = temp_wav("guard");
        let mut timeline = Timeline::with_limit(t(0), path.clone(), Duration::from_secs(1));
        timeline.push(&[0.5; 1_600], 16_000, t(100));
        // A gap far past the guard pads only up to it.
        timeline.gap(t(100), t(3 * 60 * 60 * 1_000));
        timeline.gap(t(3 * 60 * 60 * 1_000), t(6 * 60 * 60 * 1_000));
        timeline.push(&[0.5; 1_600], 16_000, t(6 * 60 * 60 * 1_000 + 100));
        let mut audio = timeline.finish(t(6 * 60 * 60 * 1_000 + 100), None);
        assert_eq!(audio.sample_count(), 16_000);
        assert_eq!(published_wav(&mut audio, &path).len(), 16_000);
        assert_eq!(
            audio.gaps,
            [
                GapSpan {
                    start_ms: 100,
                    end_ms: 1_000
                },
                GapSpan {
                    start_ms: 1_000,
                    end_ms: 6 * 60 * 60 * 1_000 + 100
                }
            ]
        );
        remove_wav(&path);
    }

    #[test]
    fn the_guard_records_where_the_audio_stopped() {
        let path = temp_wav("guard-point");
        let mut timeline = Timeline::with_limit(t(0), path.clone(), Duration::from_secs(1));
        timeline.push(&[0.5; 1_600], 16_000, t(100));
        // Past the guard: the first second is kept, the rest is one gap.
        timeline.push(&[0.5; 16_000], 16_000, t(1_100));
        let mut audio = timeline.finish(t(1_100), None);
        assert_eq!(audio.audio_stopped_at_ms(), Some(1_000));
        assert_eq!(audio.sample_count(), 16_000);
        assert_eq!(published_wav(&mut audio, &path).len(), 16_000);
        remove_wav(&path);

        // A capture that stays inside the guard says nothing.
        let path = temp_wav("guard-point-short");
        let mut timeline = Timeline::with_limit(t(0), path.clone(), Duration::from_secs(1));
        timeline.push(&[0.5; 1_600], 16_000, t(100));
        let audio = timeline.finish(t(100), None);
        assert_eq!(audio.audio_stopped_at_ms(), None);
        assert_eq!(audio.sample_count(), 1_600);
        remove_wav(&path);
    }

    #[test]
    fn a_mid_capture_write_failure_stops_where_the_file_stopped() {
        let path = temp_wav("mid-failure");
        let mut timeline = Timeline::new(t(0), path.clone());
        timeline.push(&[0.5; 1_600], 16_000, t(100));
        timeline.push(&[0.5; 1_600], 16_000, t(200));
        // The disk refuses the next chunk: 200 ms reached the file.
        timeline.write_failed(t(250));
        timeline.push(&[0.5; 1_600], 16_000, t(300));
        let mut audio = timeline.finish(t(300), None);
        assert_eq!(audio.audio_stopped_at_ms(), Some(200));
        assert_eq!(audio.sample_count(), 3_200);
        assert_eq!(published_wav(&mut audio, &path).len(), 3_200);
        assert_eq!(audio.gaps.last().map(|gap| gap.end_ms), Some(300));
        remove_wav(&path);
    }

    #[test]
    fn a_write_failure_stops_the_audio_where_the_file_stopped() {
        let dir = temp_dir("write-failure");
        fs::create_dir_all(&dir).unwrap();
        // A regular file where the bundle folder should be: `audio.wav.partial`
        // cannot be opened under it.
        let blocked = dir.join("blocked");
        fs::write(&blocked, b"not a folder").unwrap();
        let mut timeline = Timeline::new(t(0), blocked.join("audio.wav"));
        timeline.push(&[0.5; 1_600], 16_000, t(100));
        timeline.push(&[0.5; 1_600], 16_000, t(200));
        let audio = timeline.finish(t(200), None);
        // The first sound was at 0 ms and nothing reached the disk, so the audio
        // stops there instead of claiming a file.
        assert_eq!(audio.audio_stopped_at_ms(), Some(0));
        assert!(!audio.is_on_disk());
        assert_eq!(audio.sample_count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Holds every transcription until the test lets it through.
    struct GatedTranscriber(Mutex<Receiver<()>>);

    impl Transcriber for GatedTranscriber {
        fn transcribe(&self, _audio: &RecordedAudio) -> anyhow::Result<Option<TranscriptData>> {
            self.0.lock().unwrap().recv().ok();
            Ok(None)
        }
    }

    /// Waits until the one writer has taken `bundle`. Each capture's thread
    /// hands it over on its own schedule, so tests that need the first
    /// capture written first wait for it before starting the next.
    fn wait_until_writing(engine: &FakeEngine, bundle: &Path) {
        for _ in 0..1_000 {
            if engine
                .steps
                .lock()
                .unwrap()
                .iter()
                .any(|(step, dir)| *step == "finish" && dir == bundle)
            {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("{} was never written", bundle.display());
    }

    #[test]
    fn captures_finish_one_at_a_time_and_starts_wait_for_room() {
        let dir = temp_dir("bounded");
        let audio = FakeTimeline::default();
        let (gate, gated) = mpsc::channel();
        let engine = FakeEngine::new(Arc::new(GatedTranscriber(Mutex::new(gated))));
        let mut host = CaptureHost::with(engine.clone(), Some(dir.clone())).unwrap();
        let mut bundles = Vec::new();
        for _ in 0..MAX_FINISHING {
            let started = report(host.control(ScrawlCaptureAction::Start, &audio));
            let bundle = started.bundle.unwrap();
            // Some audio, so each capture has something to transcribe.
            audio.feed(
                160,
                host.active.as_ref().unwrap().t0 + Duration::from_millis(10),
            );
            thread::sleep(Duration::from_millis(20));
            host.control(ScrawlCaptureAction::Stop, &audio);
            if bundles.is_empty() {
                wait_until_writing(&engine, &bundle);
            }
            bundles.push(bundle);
        }
        assert_eq!(
            report(host.control(ScrawlCaptureAction::Status, &audio)).finishing,
            bundles
        );
        let ControlReply::Error { code, .. } = host.control(ScrawlCaptureAction::Start, &audio)
        else {
            panic!("a start past the bound must be refused");
        };
        assert_eq!(code, "busy");
        // One finishes at a time, in order; the outcome is recorded directly.
        gate.send(()).unwrap();
        let first = wait_for_last(&mut host, &audio, &bundles[0], false);
        assert_eq!(first.stage, "done");
        assert_eq!(
            report(host.control(ScrawlCaptureAction::Status, &audio)).finishing,
            bundles[1..]
        );
        gate.send(()).unwrap();
        assert_eq!(
            wait_for_last(&mut host, &audio, &bundles[1], true).stage,
            "done"
        );
        assert!(report(host.control(ScrawlCaptureAction::Start, &audio)).changed);
        host.shutdown(&audio);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_capture_queued_behind_a_slow_finish_has_already_stopped() {
        let dir = temp_dir("stopped");
        let audio = FakeTimeline::default();
        let (gate, gated) = mpsc::channel();
        let engine = FakeEngine::new(Arc::new(GatedTranscriber(Mutex::new(gated))));
        let mut host = CaptureHost::with(engine.clone(), Some(dir.clone())).unwrap();
        let steps = |engine: &FakeEngine| engine.steps.lock().unwrap().clone();
        let mut bundles = Vec::new();
        for _ in 0..2 {
            let bundle = report(host.control(ScrawlCaptureAction::Start, &audio))
                .bundle
                .unwrap();
            audio.feed(
                160,
                host.active.as_ref().unwrap().t0 + Duration::from_millis(10),
            );
            host.control(ScrawlCaptureAction::Stop, &audio);
            if bundles.is_empty() {
                wait_until_writing(&engine, &bundle);
            }
            bundles.push(bundle);
        }
        // The first is stuck transcribing; the second waits behind it, its
        // screen already stopped.
        let (first, second) = (&bundles[0], &bundles[1]);
        let mut expected = vec![
            ("finish", first.clone()),
            ("stop", first.clone()),
            ("stop", second.clone()),
        ];
        expected.sort();
        let sorted = |mut steps: Vec<_>| {
            steps.sort();
            steps
        };
        for _ in 0..1_000 {
            if sorted(steps(&engine)) == expected {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(sorted(steps(&engine)), expected);
        assert_eq!(
            report(host.control(ScrawlCaptureAction::Status, &audio)).finishing,
            bundles
        );
        gate.send(()).unwrap();
        gate.send(()).unwrap();
        assert_eq!(wait_for_last(&mut host, &audio, second, true).stage, "done");
        assert_eq!(steps(&engine).last(), Some(&("finish", second.clone())));
        host.shutdown(&audio);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Fails to start once released.
    struct StallingEngine(Mutex<Receiver<()>>);

    impl CaptureEngine for StallingEngine {
        fn start(&self, _start: Start) -> anyhow::Result<Box<dyn Recording>> {
            let _ = self.0.lock().unwrap().recv();
            anyhow::bail!("no screen to record")
        }
    }

    #[test]
    fn a_failed_start_ends_before_escape_or_the_shortcut_sees_it() {
        let dir = temp_dir("failed");
        let audio = FakeTimeline::default();
        let (release, released) = mpsc::channel();
        let mut host = CaptureHost::with(
            Arc::new(StallingEngine(Mutex::new(released))),
            Some(dir.clone()),
        )
        .unwrap();
        let first = report(host.shortcut(ShortcutAction::Record, &audio))
            .bundle
            .unwrap();
        release.send(()).unwrap();
        for _ in 0..1_000 {
            if lock(&host.outcomes).idle() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        // No control call came between: the next look ends it.
        assert_eq!(host.recording_since(&audio), None);
        assert!(!first.exists());
        // So the next press starts a capture instead of stopping one.
        let second = report(host.shortcut(ShortcutAction::Record, &audio));
        assert!(second.changed);
        assert_eq!(second.state, ScrawlCaptureState::Recording);
        assert_ne!(second.bundle.as_ref(), Some(&first));
        release.send(()).unwrap();
        host.shutdown(&audio);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_start_raced_by_stop_never_wedges_later_starts() {
        let dir = temp_dir("raced");
        let audio = FakeTimeline::default();
        let (release, released) = mpsc::channel();
        let mut host = CaptureHost::with(
            Arc::new(StallingEngine(Mutex::new(released))),
            Some(dir.clone()),
        )
        .unwrap();
        for _ in 0..3 {
            let bundle = report(host.control(ScrawlCaptureAction::Start, &audio))
                .bundle
                .unwrap();
            // The engine fails and its collector settles inside the stop,
            // after the stop saw it still starting.
            let (release, outcomes, failed) =
                (release.clone(), host.outcomes.clone(), bundle.clone());
            *audio.on_close.lock().unwrap() = Some(Box::new(move || {
                release.send(()).unwrap();
                while lock(&outcomes)
                    .last
                    .as_ref()
                    .is_none_or(|last| last.bundle != failed)
                {
                    thread::sleep(Duration::from_millis(5));
                }
            }));
            assert!(report(host.control(ScrawlCaptureAction::Stop, &audio)).changed);
            let status = report(host.control(ScrawlCaptureAction::Status, &audio));
            assert!(status.finishing.is_empty(), "{:?}", status.finishing);
            assert_eq!(status.last.unwrap().stage, "failed");
            assert!(!bundle.exists());
        }
        host.shutdown(&audio);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shutdown_cancels_the_recording_capture_and_waits_for_its_cleanup() {
        let dir = temp_dir("shutdown");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let bundle = report(host.control(ScrawlCaptureAction::Start, &audio))
            .bundle
            .unwrap();
        assert!(bundle.exists());
        host.shutdown(&audio);
        assert!(!bundle.exists());
        let last = report(host.control(ScrawlCaptureAction::Status, &audio))
            .last
            .unwrap();
        assert_eq!((last.bundle, last.stage.as_str()), (bundle, "cancelled"));
        let ControlReply::Error { code, .. } = host.control(ScrawlCaptureAction::Start, &audio)
        else {
            panic!("a stopped host starts nothing");
        };
        assert_eq!(code, "busy");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_host_is_absent_while_annotate_and_capture_are_off() {
        // While Annotate and Labs › Capture are off, no host, engine, thread,
        // or sink exists.
        if !crate::app_settings::capture_on() && !crate::labs::capture() {
            assert!(CaptureHost::start(None, &Environment::for_test()).is_none());
        }
    }

    #[test]
    fn the_shortcut_starts_and_a_later_press_stops() {
        let dir = temp_dir("shortcut");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let now = CaptureInstant::now();
        assert_eq!(host.shortcut_activity(now, &audio), ShortcutActivity::Free);
        let started = report(host.shortcut(ShortcutAction::Record, &audio));
        assert!(started.changed);
        let t0 = host.recording_since(&audio).unwrap();
        assert_eq!(
            host.shortcut_activity(t0 + Duration::from_millis(100), &audio),
            ShortcutActivity::Recording {
                elapsed: Duration::from_millis(100)
            }
        );
        let stopped = report(host.shortcut(ShortcutAction::Finish, &audio));
        assert!(stopped.changed);
        assert_eq!(stopped.state, ScrawlCaptureState::Idle);
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    fn wait_until_idle(host: &CaptureHost) {
        for _ in 0..1_000 {
            if lock(&host.outcomes).idle() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("the capture never settled");
    }

    #[test]
    fn a_discarded_capture_leaves_no_trace_and_a_pick_takes_its_place() {
        let dir = temp_dir("discard");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let first = report(host.shortcut(ShortcutAction::Record, &audio))
            .bundle
            .unwrap();
        let recording = lock(&host.outcomes).snapshot().recording.unwrap();
        assert_eq!(
            (recording.target, recording.worked),
            (TargetKind::Pointer, false)
        );
        // Some audio, so discarding also closes and removes its partial file.
        audio.feed(160, recording.since + Duration::from_millis(10));
        thread::sleep(Duration::from_millis(20));

        let discarded = report(host.command(CaptureCommand::Discard, &audio));
        assert!(discarded.changed);
        assert_eq!(
            (discarded.state, discarded.bundle),
            (ScrawlCaptureState::Idle, None)
        );
        // Views see nothing at once: no recording, nothing finishing, no
        // outcome, so the capsule can turn into the picker.
        assert_eq!(lock(&host.outcomes).snapshot(), CaptureSnapshot::default());
        assert!(audio.open.lock().unwrap().is_none(), "the sink is closed");
        wait_until_idle(&host);
        assert!(!first.exists());
        assert!(
            !first.join("audio.wav").exists() && !first.join("audio.wav.partial").exists(),
            "the streamed file is gone"
        );
        assert_eq!(lock(&host.outcomes).snapshot(), CaptureSnapshot::default());
        assert!(
            report(host.control(ScrawlCaptureAction::Status, &audio))
                .last
                .is_none()
        );

        let pick = CaptureTarget::Area {
            rect: [10.0, 20.0, 300.0, 200.0],
        };
        let second = report(host.command(CaptureCommand::Start(pick), &audio))
            .bundle
            .unwrap();
        assert_ne!(first, second);
        let recording = lock(&host.outcomes).snapshot().recording.unwrap();
        assert_eq!(
            (recording.bundle, recording.target),
            (second, TargetKind::Area)
        );
        // A pick while one records does nothing.
        let again = host.command(CaptureCommand::Start(CaptureTarget::Pointer), &audio);
        assert!(!report(again).changed);
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_iphone_capture_narrates_with_hex_audio_and_finishes_when_its_mirror_ends() {
        let dir = temp_dir("phone");
        let audio = FakeTimeline::default();
        let engine = Arc::new(FakeEngine {
            transcriber: Arc::new(FakeTranscriber),
            starts: Mutex::default(),
            steps: Steps::default(),
            refuse: false,
            phones: vec!["iPhone".into()],
        });
        let mut host = CaptureHost::with(engine.clone(), Some(dir.clone())).unwrap();
        host.command(CaptureCommand::FindPhone, &audio);
        wait_for(|| lock(&host.outcomes).snapshot().phone.as_deref() == Some("iPhone"));

        let bundle = report(host.command(CaptureCommand::Start(CaptureTarget::Phone), &audio))
            .bundle
            .unwrap();
        let recording = lock(&host.outcomes).snapshot().recording.unwrap();
        assert_eq!(recording.target, TargetKind::Phone);
        wait_for(|| !engine.starts.lock().unwrap().is_empty());
        let start = engine.starts.lock().unwrap()[0].clone();
        assert!(matches!(start.target, Target::Phone { .. }));
        assert_eq!(start.audio, AudioIn::External);
        // Some narration, so the finish has a streamed partial to publish.
        audio.feed(1_600, recording.since + Duration::from_millis(100));

        // Unplugged: the next look at the host finishes what it recorded.
        lock(&host.outcomes).phone_ended = true;
        assert_eq!(host.recording_since(&audio), None);
        let last = wait_for_last(&mut host, &audio, &bundle, true);
        assert_eq!(last.stage, "done");
        assert!(bundle.join("audio.wav").is_file());
        assert!(
            !bundle.join(scrawl_capture::recover::PARTIAL_AUDIO).exists(),
            "a finished iPhone bundle keeps no streamed partial"
        );
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    #[cfg(target_os = "macos")]
    /// Kit: Escape may be meant for the app being recorded, so it never
    /// ends a recording capture, and Hex's tap lets it through.
    #[test]
    fn escape_never_ends_a_recording_capture() {
        let dir = temp_dir("escape");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let mut shortcut = CaptureShortcut::default();
        report(host.shortcut(ShortcutAction::Record, &audio));
        let escape = crate::suppression::InputEvent::Key {
            code: 53,
            down: true,
            flags: 0,
        };
        let activity = host.shortcut_activity(CaptureInstant::now(), &audio);
        assert!(matches!(activity, ShortcutActivity::Recording { .. }));
        let action = shortcut.input(escape, Default::default(), activity);
        assert_eq!(action, ShortcutAction::None);
        host.shortcut(action, &audio);
        // The recording capsule takes no keys, so Escape reaches the app.
        assert!(!capsule_key(CapsuleKey::Escape));
        assert!(!shortcut.takes_escape());
        assert!(host.recording_since(&audio).is_some());
        // The picker before a recording still takes it.
        let grab = take_keys(CapsuleKeys::Picker, |_| {});
        assert!(shortcut.takes_escape());
        drop(grab);
        assert!(!shortcut.takes_escape());
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_mirror_ending_never_stops_a_screen_capture() {
        let dir = temp_dir("phone-ended");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        report(host.shortcut(ShortcutAction::Record, &audio));
        lock(&host.outcomes).phone_ended = true;
        assert!(host.recording_since(&audio).is_some());
        assert!(!lock(&host.outcomes).phone_ended);
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    fn wait_for(done: impl Fn() -> bool) {
        for _ in 0..1_000 {
            if done() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out");
    }

    #[test]
    fn a_switch_never_shows_nothing_recording() {
        let feed: &'static Feed = Box::leak(Box::new(Feed::new()));
        let dir = temp_dir("switch");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        lock(&host.outcomes).feed = feed;
        let first = report(host.shortcut(ShortcutAction::Record, &audio))
            .bundle
            .unwrap();
        let watch = feed.watch();
        assert_eq!(watch.changed().unwrap().recording.unwrap().bundle, first);

        let pick = CaptureTarget::Display { at: [5.0, 5.0] };
        let switched = report(host.command(CaptureCommand::Switch(pick), &audio));
        let second = switched.bundle.unwrap();
        assert_ne!(first, second);
        assert_eq!(switched.state, ScrawlCaptureState::Recording);
        // One publish: the new recording, never the gap before it.
        let seen = watch.changed().unwrap();
        let recording = seen.recording.unwrap();
        assert_eq!(
            (recording.bundle, recording.target),
            (second, TargetKind::Display)
        );
        assert!(seen.finishing.is_empty() && seen.last.is_none());
        wait_until_idle_but_one(&host);
        assert!(!first.exists());
        assert!(lock(&host.outcomes).snapshot().last.is_none());
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_capture_stays_quiet_until_it_stops_is_cancelled_or_hex_quits() {
        use crate::audio::recording_environment::Effect::Mute;
        use crate::audio::recording_environment::observed::{
            self,
            Event::{Held, Restored},
        };
        let dir = temp_dir("quiet");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let (environment, events) = observed::controller();
        host.environment = Some(environment.clone());
        host.audio_behavior = Some(crate::app_settings::RecordingAudioBehavior::Mute);
        let settled = || observed::settled(&environment, &events);

        let start = |host: &mut CaptureHost| {
            report(host.control(ScrawlCaptureAction::Start, &audio))
                .bundle
                .unwrap()
        };
        start(&mut host);
        assert_eq!(settled(), [Held(Mute)]);
        // A switch keeps output muted from one capture to the next.
        let switch = CaptureCommand::Switch(CaptureTarget::Pointer);
        let bundle = report(host.command(switch, &audio)).bundle.unwrap();
        assert_eq!(settled(), []);
        report(host.control(ScrawlCaptureAction::Stop, &audio));
        assert_eq!(settled(), [Restored(Mute)]);
        wait_for_last(&mut host, &audio, &bundle, true);

        let bundle = start(&mut host);
        assert_eq!(settled(), [Held(Mute)]);
        report(host.control(ScrawlCaptureAction::Cancel, &audio));
        assert_eq!(settled(), [Restored(Mute)]);
        wait_for_last(&mut host, &audio, &bundle, true);

        start(&mut host);
        assert_eq!(settled(), [Held(Mute)]);
        host.shutdown(&audio);
        assert_eq!(settled(), [Restored(Mute)]);
        fs::remove_dir_all(dir).ok();
    }

    /// A Screenshots recording of the computer's sound must not mute it,
    /// and one with no microphone has no voice to quiet anything for.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_screenshots_recording_quiets_only_for_a_voice_over_silence() {
        use crate::audio::recording_environment::Effect::Mute;
        use crate::audio::recording_environment::observed::{
            self,
            Event::{Held, Restored},
        };
        assert!(wants_quiet(false, &microphone::Choice::Timeline));
        assert!(!wants_quiet(false, &microphone::Choice::Silent));
        assert!(!wants_quiet(true, &microphone::Choice::Timeline));

        let dir = temp_dir("clip-quiet");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let (environment, events) = observed::controller();
        host.environment = Some(environment.clone());
        host.audio_behavior = Some(crate::app_settings::RecordingAudioBehavior::Mute);
        let settled = || observed::settled(&environment, &events);
        let clip = || CaptureCommand::Clip(CaptureTarget::Pointer);

        let bundle = report(host.command(clip(), &audio)).bundle.unwrap();
        assert_eq!(settled(), [Held(Mute)]);
        report(host.control(ScrawlCaptureAction::Cancel, &audio));
        assert_eq!(settled(), [Restored(Mute)]);
        wait_for_last(&mut host, &audio, &bundle, true);

        crate::app_settings::queue_screenshot_choice(Arc::new(|settings| {
            settings.record_system_audio = true;
        }));
        report(host.command(clip(), &audio)).bundle.unwrap();
        assert_eq!(settled(), []);
        host.shutdown(&audio);
        assert_eq!(settled(), []);
        fs::remove_dir_all(dir).ok();
    }

    fn wait_until_idle_but_one(host: &CaptureHost) {
        for _ in 0..1_000 {
            if lock(&host.outcomes).unfinished.len() == 1 {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("the discarded capture never settled");
    }

    #[test]
    fn discarded_captures_never_count_against_the_writers() {
        let dir = temp_dir("discard-busy");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        // Discards still being removed are not captures being written.
        let mut outcomes = lock(&host.outcomes);
        for index in 0..MAX_FINISHING {
            let bundle = dir.join(format!("gone-{index}"));
            outcomes.start(bundle.clone(), t(0), TargetKind::Pointer, false);
            outcomes.stopped(&bundle, End::Discard);
        }
        assert_eq!(outcomes.finishing_count(), 0);
        drop(outcomes);
        assert!(
            report(host.command(CaptureCommand::Start(CaptureTarget::Pointer), &audio)).changed
        );
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_switch_with_no_room_to_start_keeps_the_recording() {
        let dir = temp_dir("switch-busy");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let recording = report(host.control(ScrawlCaptureAction::Start, &audio))
            .bundle
            .unwrap();
        {
            let mut outcomes = lock(&host.outcomes);
            for index in 0..MAX_FINISHING {
                let bundle = dir.join(format!("writing-{index}"));
                outcomes.start(bundle.clone(), t(0), TargetKind::Pointer, false);
                outcomes.stopped(&bundle, End::Finish);
            }
        }
        let switch = CaptureCommand::Switch(CaptureTarget::Pointer);
        assert!(matches!(
            host.command(switch, &audio),
            ControlReply::Error { code, .. } if code == "busy"
        ));
        let snapshot = lock(&host.outcomes).snapshot();
        assert_eq!(snapshot.recording.unwrap().bundle, recording);
        assert_eq!(snapshot.last, None);
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_switch_that_cannot_start_after_its_discard_settles_failed() {
        let dir = temp_dir("switch-failed");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let first = report(host.control(ScrawlCaptureAction::Start, &audio))
            .bundle
            .unwrap();
        // No captures folder can be made: the new bundle fails.
        fs::remove_dir_all(&dir).unwrap();
        fs::write(&dir, "").unwrap();
        let switch = CaptureCommand::Switch(CaptureTarget::Pointer);
        assert!(matches!(
            host.command(switch, &audio),
            ControlReply::Error { code, .. } if code == "failed"
        ));
        let snapshot = lock(&host.outcomes).snapshot();
        assert_eq!(snapshot.recording, None);
        let last = snapshot.last.unwrap();
        assert_eq!((last.bundle, last.stage), (first, Stage::Failed));
        assert!(last.error.is_some());
        host.shutdown(&audio);
        fs::remove_file(dir).ok();
    }

    #[test]
    fn a_pick_that_cannot_start_says_why() {
        let dir = temp_dir("closed");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let closed = CaptureCommand::Start(CaptureTarget::Window { id: 0 });
        let bundle = report(host.command(closed, &audio)).bundle.unwrap();
        // The failed start can clear the recording before this reads it.
        if let Some(recording) = lock(&host.outcomes).snapshot().recording {
            assert_eq!(recording.target, TargetKind::Window);
        }
        let last = wait_for_last(&mut host, &audio, &bundle, true);
        assert_eq!(last.stage, "failed");
        assert!(!bundle.exists());
        let settled = lock(&host.outcomes).snapshot().last.unwrap();
        assert_eq!(settled.error.as_deref(), Some("the window closed"));
        assert!(matches!(
            host.command(CaptureCommand::Inspect, &audio),
            ControlReply::Error { .. }
        ));
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn route_commands_wait_for_a_routed_capture() {
        let dir = temp_dir("route");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        let commands = [
            CaptureCommand::Send {
                to: "ses_a".into(),
                always: true,
            },
            CaptureCommand::Undo,
        ];
        for command in commands {
            assert!(report(host.command(command, &audio)).changed);
        }
        host.shutdown(&audio);
        let snapshot = lock(&host.outcomes).snapshot();
        assert_eq!(snapshot.last, None);
        assert!(matches!(
            host.command(CaptureCommand::Undo, &audio),
            ControlReply::Error { code, .. } if code == "busy"
        ));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_first_click_or_scroll_means_work_started() {
        let live = LiveInput(Arc::default());
        let outcomes = SharedOutcomes::default();
        let bundle = PathBuf::from("/work.scrawl");
        lock(&outcomes).start(bundle.clone(), t(0), TargetKind::Pointer, false);
        live.recording(Some(&bundle));
        live.attach(&bundle, InputSink::default(), t(0), false, &outcomes);
        let (sender, received) = mpsc::sync_channel(4);
        let pointer = |x| {
            Tapped::Pointer(HostInput::Moved {
                x,
                y: 0.0,
                modifiers: Modifiers::default(),
            })
        };
        sender.send((t(10), pointer(1.0))).unwrap();
        sender
            .send((
                t(20),
                Tapped::Pointer(HostInput::Button {
                    down: true,
                    right: false,
                    x: 1.0,
                    y: 0.0,
                    modifiers: Modifiers::default(),
                }),
            ))
            .unwrap();
        drop(sender);
        live.forward(received);
        assert!(lock(&outcomes).snapshot().recording.unwrap().worked);
    }

    #[test]
    fn input_reaches_only_the_capture_that_is_recording() {
        let live = LiveInput(Arc::default());
        let sink = InputSink::default();
        let (first, second) = (PathBuf::from("/a.scrawl"), PathBuf::from("/b.scrawl"));
        // A capture stopped before its engine started never takes input.
        live.recording(Some(&first));
        live.recording(None);
        let outcomes = SharedOutcomes::default();
        live.attach(&first, sink.clone(), t(0), false, &outcomes);
        assert!(!live.state().is_attached());
        // An old collector detaching never takes the new capture's input.
        live.recording(Some(&second));
        live.attach(&second, sink, t(0), false, &outcomes);
        live.detach(&first);
        assert!(live.state().is_attached());
        live.recording(None);
        assert!(!live.state().is_attached());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_shortcut_records_once_its_keys_come_up() {
        use crate::app_settings::{OPTION_KEY_MASK, SHIFT_KEY_MASK};
        use crate::suppression::InputEvent;
        use ShortcutAction::*;
        let hotkeys = crate::app_settings::RuntimeHotkeys {
            capture: Some(crate::app_settings::HotkeyBinding::capture_default().runtime()),
            ..Default::default()
        };
        let code = crate::app_settings::HotkeyBinding::capture_default()
            .key
            .unwrap()
            .code;
        let chord = OPTION_KEY_MASK | SHIFT_KEY_MASK;
        let key = |down, flags| InputEvent::Key { code, down, flags };
        let escape = InputEvent::Key {
            code: 53,
            down: true,
            flags: chord,
        };
        let free = ShortcutActivity::Free;
        let mut shortcut = CaptureShortcut::default();

        // Held as long as you like, autorepeats and all: nothing yet.
        assert_eq!(shortcut.input(key(true, chord), hotkeys, free), None);
        assert!(shortcut.armed());
        assert_eq!(shortcut.input(key(true, chord), hotkeys, free), None);
        assert_eq!(shortcut.input(key(false, chord), hotkeys, free), None);
        // One modifier coming up starts it.
        assert_eq!(
            shortcut.input(InputEvent::Flags(OPTION_KEY_MASK), hotkeys, free),
            Record
        );
        assert!(!shortcut.armed());
        assert_eq!(shortcut.input(InputEvent::Flags(0), hotkeys, free), None);

        // Escape before the keys come up cancels; the release then does nothing.
        assert_eq!(shortcut.input(key(true, chord), hotkeys, free), None);
        assert_eq!(shortcut.input(escape, hotkeys, free), Cancel);
        assert_eq!(shortcut.input(key(false, 0), hotkeys, free), None);
        assert_eq!(shortcut.input(InputEvent::Flags(0), hotkeys, free), None);

        // A capture started another way meanwhile (`hex capture start`):
        // Escape only disarms the press, and ends nothing.
        assert_eq!(shortcut.input(key(true, chord), hotkeys, free), None);
        let started = ShortcutActivity::Recording {
            elapsed: Duration::from_secs(2),
        };
        assert_eq!(shortcut.input(escape, hotkeys, started), None);
        assert!(!shortcut.armed());
        assert_eq!(shortcut.input(key(false, 0), hotkeys, started), None);
        assert_eq!(shortcut.input(InputEvent::Flags(0), hotkeys, started), None);
        // And a recording one never hears it.
        assert_eq!(shortcut.input(escape, hotkeys, started), None);

        // While recording a tap finishes as it comes up, except right
        // after the start.
        let recording = |ms| ShortcutActivity::Recording {
            elapsed: Duration::from_millis(ms),
        };
        assert_eq!(
            shortcut.input(key(true, chord), hotkeys, recording(100)),
            None
        );
        assert_eq!(
            shortcut.input(key(false, chord), hotkeys, recording(150)),
            None
        );
        assert_eq!(
            shortcut.input(key(true, chord), hotkeys, recording(400)),
            None
        );
        assert_eq!(
            shortcut.input(key(true, chord), hotkeys, recording(500)),
            None,
            "an autorepeat"
        );
        assert_eq!(
            shortcut.input(key(false, chord), hotkeys, recording(520)),
            Finish
        );
        assert_eq!(
            shortcut.input(InputEvent::Flags(0), hotkeys, recording(530)),
            None
        );
        // Held past DRAW_HOLD it drew: letting go finishes nothing.
        assert_eq!(
            shortcut.input(key(true, chord), hotkeys, recording(2_000)),
            None
        );
        drawing::age_key_down_for_test(2 * DRAW_HOLD);
        assert_eq!(
            shortcut.input(
                InputEvent::Flags(OPTION_KEY_MASK),
                hotkeys,
                recording(2_600)
            ),
            None
        );
        assert_eq!(
            shortcut.input(key(false, 0), hotkeys, recording(2_610)),
            None
        );
        // Capture ending while the Annotate key is held resets drawing so the
        // next capture's tap finishes cleanly instead of reading as Drew.
        let live = LiveInput::shared().expect("capture-input thread");
        let first = PathBuf::from("/tmp/hex-draw-reset-1");
        let second = PathBuf::from("/tmp/hex-draw-reset-2");
        live.recording(Some(&first));
        assert_eq!(
            shortcut.input(key(true, chord), hotkeys, recording(3_000)),
            None
        );
        drawing::age_key_down_for_test(2 * DRAW_HOLD);
        // Capture 1 ends (e.g. capsule Stop) while the key is still down.
        live.recording(Option::None);
        // Releasing the old key after capture end must not spuriously finish.
        assert_eq!(shortcut.input(key(false, 0), hotkeys, free), None);
        // Capture 2 starts; a fresh tap before attach must stop it.
        live.recording(Some(&second));
        assert_eq!(
            shortcut.input(key(true, chord), hotkeys, recording(400)),
            None
        );
        assert_eq!(
            shortcut.input(key(false, chord), hotkeys, recording(450)),
            Finish
        );
        live.recording(Option::None);
        // While picking, the picker records.
        let picking = ShortcutActivity::Capsule;
        assert_eq!(shortcut.input(key(true, chord), hotkeys, picking), Pick);
        assert_eq!(shortcut.input(key(false, chord), hotkeys, picking), None);

        // The key without its modifiers is typing; with captures off, nothing.
        assert_eq!(shortcut.input(key(true, 0), hotkeys, free), None);
        assert_eq!(shortcut.input(key(false, 0), hotkeys, free), None);
        assert_eq!(
            shortcut.input(key(true, chord), Default::default(), free),
            None
        );
        assert!(!shortcut.armed());

        // A release lost while shortcuts were suspended never eats a press,
        // and an armed press records nothing.
        assert_eq!(shortcut.input(key(true, chord), hotkeys, free), None);
        shortcut.reset();
        assert_eq!(shortcut.input(InputEvent::Flags(0), hotkeys, free), None);
        assert_eq!(shortcut.input(key(true, chord), hotkeys, free), None);
        assert!(shortcut.armed());
    }

    /// One test, since the grab is the process's.
    #[test]
    fn the_newest_grab_takes_only_its_keys_until_it_drops() {
        let (sent, keys) = mpsc::channel();
        let first = {
            let sent = sent.clone();
            take_keys(CapsuleKeys::Picker, move |key| sent.send((1, key)).unwrap())
        };
        let second = take_keys(CapsuleKeys::Picker, move |key| sent.send((2, key)).unwrap());
        assert!(picking() && wants_escape());
        assert!(capsule_key(CapsuleKey::Shortcut));
        drop(first);
        assert!(capsule_key(CapsuleKey::Escape));

        // Suggestions: the capture shortcut opens the search; never Escape,
        // and no typing: it is the app's in front.
        second.set(CapsuleKeys::Suggest {
            cycle: false,
            search: false,
        });
        let dir = temp_dir("grab-activity");
        let audio = FakeTimeline::default();
        let mut host = CaptureHost::with(
            FakeEngine::new(Arc::new(FakeTranscriber)),
            Some(dir.clone()),
        )
        .unwrap();
        assert!(suggesting() && !wants_escape() && !list_open());
        assert_eq!(
            host.shortcut_activity(CaptureInstant::now(), &audio),
            ShortcutActivity::Capsule,
            "compact/suggesting capsule claims the capture shortcut"
        );
        assert!(!capsule_key(CapsuleKey::Escape));
        assert!(capsule_key(CapsuleKey::Press), "a press may fold them");
        assert!(capsule_key(CapsuleKey::Shift(true)), "Shift shows the rule");
        assert!(capsule_key(CapsuleKey::Shortcut), "the shortcut searches");
        assert!(!capsule_key(CapsuleKey::Text("1".into())));
        assert!(!capsule_key(CapsuleKey::Tab { shift: false }));
        assert!(!capsule_key(CapsuleKey::Return { shift: false }));
        // The pointer on them: text starts the search, and nothing else
        // changes (Escape, Backspace, the arrows, a leading space are still
        // the app's).
        second.set(CapsuleKeys::Suggest {
            cycle: false,
            search: true,
        });
        assert!(suggesting());
        assert!(capsule_key(CapsuleKey::Text("h".into())));
        assert!(capsule_key(CapsuleKey::Text("É".into())));
        assert!(!capsule_key(CapsuleKey::Text(" ".into())));
        for key in [
            CapsuleKey::Escape,
            CapsuleKey::Edit(EditKey::Backspace(TextStep::Char)),
            CapsuleKey::Edit(EditKey::SelectAll),
            CapsuleKey::Edit(EditKey::Left {
                step: TextStep::Char,
                shift: false,
            }),
            CapsuleKey::Up,
            CapsuleKey::Down,
            CapsuleKey::Return { shift: false },
            CapsuleKey::Tab { shift: false },
        ] {
            assert!(!capsule_key(key.clone()), "{key:?}");
        }
        // A toast appearing over another app never takes its Return or Tab.
        second.set(CapsuleKeys::Suggest {
            cycle: true,
            search: false,
        });
        assert!(suggesting());
        assert!(!capsule_key(CapsuleKey::Tab { shift: false }));
        assert!(!capsule_key(CapsuleKey::Return { shift: false }));
        second.set(CapsuleKeys::Suggest {
            cycle: true,
            search: true,
        });
        assert!(capsule_key(CapsuleKey::Tab { shift: false }));
        assert!(capsule_key(CapsuleKey::Return { shift: false }));
        assert!(!capsule_key(CapsuleKey::Return { shift: true }));
        // Labs › Arrow keys pick a session: the arrows, Return and Escape
        // too, but still no typing until the pointer is on them.
        second.set(CapsuleKeys::Arrows { search: false });
        assert!(suggesting());
        for key in [
            CapsuleKey::Up,
            CapsuleKey::Down,
            CapsuleKey::Return { shift: false },
            CapsuleKey::Return { shift: true },
            CapsuleKey::Escape,
            CapsuleKey::Shortcut,
        ] {
            assert!(capsule_key(key.clone()), "{key:?}");
        }
        assert!(!capsule_key(CapsuleKey::Text("h".into())));
        assert!(!capsule_key(CapsuleKey::Tab { shift: false }));
        assert!(!capsule_key(CapsuleKey::Edit(EditKey::Backspace(
            TextStep::Char
        ))));
        second.set(CapsuleKeys::List);
        assert!(!suggesting());
        assert!(list_open() && !wants_escape());
        assert!(capsule_key(CapsuleKey::Text("ho".into())));
        assert!(capsule_key(CapsuleKey::Press));
        // The search lets the capture shortcut through: it records anew.
        assert!(!capsule_key(CapsuleKey::Shortcut));
        assert_eq!(
            host.shortcut_activity(CaptureInstant::now(), &audio),
            ShortcutActivity::Free,
            "open search list lets the listener record anew"
        );
        host.shutdown(&audio);
        fs::remove_dir_all(dir).ok();
        drop(second);
        assert!(!picking() && !list_open());
        assert!(!capsule_key(CapsuleKey::Escape));
        assert_eq!(
            keys.try_iter().collect::<Vec<_>>(),
            [
                (2, CapsuleKey::Shortcut),
                (2, CapsuleKey::Escape),
                (2, CapsuleKey::Press),
                (2, CapsuleKey::Shift(true)),
                (2, CapsuleKey::Shortcut),
                (2, CapsuleKey::Text("h".into())),
                (2, CapsuleKey::Text("É".into())),
                (2, CapsuleKey::Tab { shift: false }),
                (2, CapsuleKey::Return { shift: false }),
                (2, CapsuleKey::Up),
                (2, CapsuleKey::Down),
                (2, CapsuleKey::Return { shift: false }),
                (2, CapsuleKey::Return { shift: true }),
                (2, CapsuleKey::Escape),
                (2, CapsuleKey::Shortcut),
                (2, CapsuleKey::Text("ho".into())),
                (2, CapsuleKey::Press),
            ]
        );
    }

    #[test]
    fn the_open_list_reads_keys_and_leaves_command_chords_to_the_app() {
        let (shift, option, command, control) = (1 << 17, 1 << 19, 1 << 20, 1 << 18);
        let key = |key| ListTap::Key(key);
        assert_eq!(list_key(53, 0, "\u{1b}"), key(CapsuleKey::Escape));
        assert_eq!(
            list_key(36, 0, "\r"),
            key(CapsuleKey::Return { shift: false })
        );
        assert_eq!(
            list_key(76, shift, "\u{3}"),
            key(CapsuleKey::Return { shift: true })
        );
        assert_eq!(list_key(48, 0, "\t"), key(CapsuleKey::Tab { shift: false }));
        assert_eq!(list_key(126, 0, ""), key(CapsuleKey::Up));
        assert_eq!(list_key(125, 0, ""), key(CapsuleKey::Down));
        assert_eq!(
            list_key(51, 0, "\u{7f}"),
            key(CapsuleKey::Edit(EditKey::Backspace(TextStep::Char)))
        );
        assert_eq!(
            list_key(51, option, "\u{7f}"),
            key(CapsuleKey::Edit(EditKey::Backspace(TextStep::Word)))
        );
        assert_eq!(
            list_key(51, command, "\u{7f}"),
            key(CapsuleKey::Edit(EditKey::Backspace(TextStep::Line)))
        );
        assert_eq!(
            list_key(117, 0, "\u{f728}"),
            key(CapsuleKey::Edit(EditKey::Delete(TextStep::Char)))
        );
        assert_eq!(
            list_key(123, 0, ""),
            key(CapsuleKey::Edit(EditKey::Left {
                step: TextStep::Char,
                shift: false,
            }))
        );
        assert_eq!(
            list_key(124, option | shift, ""),
            key(CapsuleKey::Edit(EditKey::Right {
                step: TextStep::Word,
                shift: true,
            }))
        );
        assert_eq!(
            list_key(123, command, ""),
            key(CapsuleKey::Edit(EditKey::Left {
                step: TextStep::Line,
                shift: false,
            }))
        );
        assert_eq!(
            list_key(115, 0, ""),
            key(CapsuleKey::Edit(EditKey::Home { shift: false }))
        );
        assert_eq!(
            list_key(119, shift, ""),
            key(CapsuleKey::Edit(EditKey::End { shift: true }))
        );
        assert_eq!(
            list_key(0, command, "a"),
            key(CapsuleKey::Edit(EditKey::SelectAll))
        );
        // Digits are typed, never picks: session names have numbers.
        assert_eq!(list_key(18, 0, "1"), key(CapsuleKey::Text("1".into())));
        assert_eq!(list_key(19, shift, "@"), key(CapsuleKey::Text("@".into())));
        assert_eq!(list_key(29, 0, "0"), key(CapsuleKey::Text("0".into())));
        assert_eq!(list_key(18, option, "¡"), key(CapsuleKey::Text("¡".into())));
        assert_eq!(list_key(4, shift, "H"), key(CapsuleKey::Text("H".into())));
        assert_eq!(list_key(116, 0, ""), ListTap::Swallow);
        assert_eq!(list_key(9, command, "v"), ListTap::Pass);
        assert_eq!(list_key(0, command | shift, "a"), ListTap::Pass);
        assert_eq!(list_key(53, control, "\u{1b}"), ListTap::Pass);
    }

    #[test]
    fn tap_flags_become_modifiers() {
        let held = modifiers(0x0008_0000 | 0x0002_0000);
        assert!(held.option && held.shift && !held.command && !held.control);
        assert!(!held.shift_only());
        assert!(modifiers(0x0002_0000).shift_only());
    }

    #[test]
    fn the_snapshot_follows_a_capture_and_ignores_late_progress() {
        let feed: &'static Feed = Box::leak(Box::new(Feed::new()));
        let watch = feed.watch();
        assert_eq!(watch.changed(), Some(CaptureSnapshot::default()));
        assert_eq!(watch.changed(), None);

        let mut outcomes = Outcomes::on(feed);
        let (one, two) = (PathBuf::from("/c/one"), PathBuf::from("/c/two"));
        let since = CaptureInstant::from_nanos(5);
        outcomes.start(one.clone(), since, TargetKind::Pointer, false);
        let recording = watch.changed().unwrap();
        assert_eq!(
            recording.recording,
            Some(RecordingCapture {
                bundle: one.clone(),
                since,
                screen: false,
                target: TargetKind::Pointer,
                worked: false,
                clip: false,
            })
        );
        outcomes.progress(&one, Stage::Recording);
        // Changes coalesce into the latest snapshot.
        outcomes.stopped(&one, End::Finish);
        outcomes.progress(&one, Stage::Transcribing);
        let finishing = watch.changed().unwrap();
        assert!(finishing.generation >= recording.generation + 3);
        assert_eq!(finishing.recording, None);
        assert_eq!(
            finishing.finishing,
            [FinishingCapture {
                bundle: one.clone(),
                stage: Stage::Transcribing,
                cancelling: false
            }]
        );

        // A second capture records while the first is written.
        outcomes.start(two.clone(), since, TargetKind::Window, false);
        outcomes.stopped(&two, End::Cancel);
        // A cancelled capture's stage stays put.
        outcomes.progress(&two, Stage::Writing);
        outcomes.settle(
            one.clone(),
            CaptureEnd::Written {
                audio: Written {
                    words: 3,
                    gaps: 0,
                    audio_stopped_at_ms: None,
                    missing_transcript: None,
                    transcript_pending: false,
                    deferred_transcript: None,
                },
                copy_error: None,
                route: None,
            },
        );
        let done = watch.changed().unwrap();
        assert_eq!(
            done.finishing,
            [FinishingCapture {
                bundle: two.clone(),
                stage: Stage::Stopping,
                cancelling: true
            }]
        );
        let last = done.last.clone().unwrap();
        assert_eq!(
            (last.bundle, last.stage, last.words, last.route),
            (one.clone(), Stage::Done, Some(3), None)
        );

        // Only the newest capture's route shows.
        outcomes.routed(&two, CaptureRoute::looking());
        assert_eq!(watch.changed(), None);
        outcomes.routed(&one, CaptureRoute::looking());
        let routed = watch.changed().unwrap();
        assert_eq!(
            routed.last.clone().unwrap().route,
            Some(CaptureRoute::looking())
        );
        outcomes.routed(&one, CaptureRoute::looking());
        assert_eq!(watch.changed(), None);
        let done = routed;

        // The engine's own Done and other late progress change nothing.
        outcomes.progress(&one, Stage::Done);
        outcomes.progress(&one, Stage::Writing);
        outcomes.stopped(&one, End::Finish);
        assert_eq!(watch.changed(), None);
        assert_eq!(feed.snapshot(), done);

        outcomes.settle(two.clone(), CaptureEnd::Cancelled);
        let idle = watch.wait(Duration::from_secs(1)).unwrap();
        assert!(idle.recording.is_none() && idle.finishing.is_empty());
        assert_eq!(idle.last.unwrap().stage, Stage::Cancelled);
        assert!(outcomes.idle());

        // Settling a discarded capture as Failed never replaces `last`.
        let three = PathBuf::from("/c/three");
        outcomes.start(three.clone(), since, TargetKind::Pointer, false);
        outcomes.stopped(&three, End::Discard);
        let before = watch.changed().unwrap();
        assert_eq!(before.last.as_ref().unwrap().bundle, two);
        outcomes.settle(three.clone(), CaptureEnd::Failed("late error".into()));
        assert_eq!(watch.changed(), None);
        assert!(outcomes.idle());
        assert_eq!(feed.snapshot().last.as_ref().unwrap().bundle, two);

        // Late progress after a Failed settle changes nothing.
        let four = PathBuf::from("/c/four");
        outcomes.start(four.clone(), since, TargetKind::Pointer, false);
        outcomes.stopped(&four, End::Finish);
        outcomes.settle(four.clone(), CaptureEnd::Failed("encoder exited".into()));
        let failed = watch.changed().unwrap();
        assert_eq!(
            failed.last.as_ref().unwrap().error.as_deref(),
            Some("encoder exited")
        );
        outcomes.progress(&four, Stage::Writing);
        assert_eq!(watch.changed(), None);

        // A dropped watcher stops being woken.
        drop(watch);
        outcomes.start(one, since, TargetKind::Pointer, false);
        assert!(feed.watchers.lock().unwrap().is_empty());
    }

    fn words(times: &[(&str, i64, i64)]) -> Vec<TimedWord> {
        times
            .iter()
            .map(|&(text, start_ms, end_ms)| TimedWord {
                start_ms,
                end_ms,
                text: text.into(),
            })
            .collect()
    }

    fn times(words: &[WordTiming]) -> Vec<(u64, u64)> {
        words.iter().map(|word| (word.t0, word.t1)).collect()
    }

    #[test]
    fn word_times_move_earlier_by_the_measured_lag() {
        let lag = word_lag(TranscriptionModelId::ParakeetUnifiedEnglish);
        let corrected = corrected_words(
            words(&[
                // The first word counts as after a pause.
                ("one", 600, 900),
                ("two", 900, 1_200),
                // 400 ms since "two" ended: a pause.
                ("three", 1_600, 1_900),
                // 200 ms: not a pause.
                ("four", 2_100, 2_150),
            ]),
            lag,
        );
        assert_eq!(
            times(&corrected),
            [(80, 705), (620, 1_005), (1_080, 1_705), (1_820, 1_955)]
        );
        assert_eq!(corrected[2].text, "three");

        // Times stay at 0 or later and never go backwards.
        let clamped = corrected_words(
            words(&[("a", 100, 150), ("b", 1_000, 1_300), ("c", 900, 950)]),
            lag,
        );
        assert_eq!(times(&clamped), [(0, 0), (480, 1_105), (620, 1_105)]);
    }

    #[test]
    fn only_a_measured_model_and_file_is_corrected() {
        for (model, _, lag) in WORD_LAGS {
            assert_eq!(
                word_lag(*model),
                Some(lag),
                "{} has a new pinned file: measure its word lag again \
                 (docs/hex-annotation.md) before keeping the correction",
                model.as_str()
            );
        }
        assert_eq!(word_lag(TranscriptionModelId::ParakeetV3), None);
        assert_eq!(word_lag(TranscriptionModelId::AppleSpeech), None);
        let raw = corrected_words(words(&[("one", 600, 900), ("two", 900, 1_200)]), None);
        assert_eq!(times(&raw), [(600, 900), (900, 1_200)]);
    }
}
