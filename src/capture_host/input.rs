use super::*;

// ---------------------------------------------------------------------------
// Input from Hex's event tap.

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// What the session tap reports while a capture records.
#[derive(Clone, Debug)]
pub enum Tapped {
    /// A pointer, scroll, or modifier event, in global top-left points.
    Pointer(HostInput),
    /// A fresh key press (never an autorepeat) and the modifiers held.
    Key { code: u16, flags: u64 },
}

/// The capture is recording and its engine took input: the tap reports.
static TAP_RECORDING: AtomicBool = AtomicBool::new(false);

static TAP_INPUT: OnceLock<SyncSender<(CaptureInstant, Tapped)>> = OnceLock::new();
static DROPPED_INPUT: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
thread_local! {
    static TEST_TAP: std::cell::RefCell<Option<Vec<Tapped>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` on this thread as if a capture recorded, and returns what the
/// tap reported to it.
#[cfg(all(test, target_os = "macos"))]
pub fn tapped_while(f: impl FnOnce()) -> Vec<Tapped> {
    TEST_TAP.set(Some(Vec::new()));
    f();
    TEST_TAP.take().unwrap_or_default()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// The session tap reports pointer and key input: only while a capture
/// records.
pub fn wants_input() -> bool {
    #[cfg(test)]
    if TEST_TAP.with_borrow(Option::is_some) {
        return true;
    }
    TAP_RECORDING.load(Ordering::Acquire)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// Called on the event tap's thread; never blocks. A full queue drops the
/// event (counted, logged once the capture stops).
pub fn report_input(at: CaptureInstant, input: Tapped) {
    #[cfg(test)]
    if TEST_TAP
        .with_borrow_mut(|tapped| tapped.as_mut().map(|tapped| tapped.push(input.clone())))
        .is_some()
    {
        return;
    }
    if !wants_input() {
        return;
    }
    if let Some(sender) = TAP_INPUT.get()
        && sender.try_send((at, input)).is_err()
    {
        DROPPED_INPUT.fetch_add(1, Ordering::Relaxed);
    }
}

/// The modifiers in a CGEvent's flags.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn modifiers(flags: u64) -> Modifiers {
    const SHIFT: u64 = 0x0002_0000;
    const CONTROL: u64 = 0x0004_0000;
    const OPTION: u64 = 0x0008_0000;
    const COMMAND: u64 = 0x0010_0000;
    Modifiers {
        command: flags & COMMAND != 0,
        control: flags & CONTROL != 0,
        option: flags & OPTION != 0,
        shift: flags & SHIFT != 0,
    }
}

/// The recording capture's input target, shared by the host (which says
/// which capture records), its collector (which attaches the engine's sink
/// once the engine started), and the process's one `capture-input` thread.
#[derive(Clone)]
pub(super) struct LiveInput(pub(super) Arc<Mutex<InputState>>);

static SHARED_INPUT: Mutex<Option<LiveInput>> = Mutex::new(None);

/// The recording capture's [`InkSource`], kept apart from [`LiveInput`]'s
/// lock: the `capture-input` thread holds that lock while a pen release ends
/// its stroke ([`end_stroke`]), which reads the pointer from here, so reading
/// it through that lock deadlocked the thread and, with it, every view that
/// asks for the ink.
static INK: Mutex<Option<InkSource>> = Mutex::new(None);

pub(super) fn set_ink(source: Option<InkSource>) {
    *INK.lock().unwrap_or_else(|error| error.into_inner()) = source;
}

/// Slippy borrows the overlay only while Annotate isn't using it.
#[cfg(target_os = "macos")]
pub(crate) fn attach_visual_ink(
    telemetry: Arc<SharedCaptureTelemetry>,
    t0: CaptureInstant,
) -> bool {
    let mut ink = INK.lock().unwrap_or_else(|error| error.into_inner());
    if ink.is_some() {
        return false;
    }
    *ink = Some(InkSource { telemetry, t0 });
    true
}

#[cfg(target_os = "macos")]
pub(crate) fn detach_visual_ink(telemetry: &Arc<SharedCaptureTelemetry>) {
    let mut ink = INK.lock().unwrap_or_else(|error| error.into_inner());
    if ink
        .as_ref()
        .is_some_and(|s| Arc::ptr_eq(&s.telemetry, telemetry))
    {
        *ink = None;
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn visual_ink_only_detaches_its_own_source_and_yields_to_annotate() {
    let visual = InputSink::default().telemetry().clone();
    let annotate = InputSink::default().telemetry().clone();
    let t0 = CaptureInstant::now();
    assert!(attach_visual_ink(visual.clone(), t0));
    let source = ink_source().unwrap();
    assert!(Arc::ptr_eq(&source.telemetry, &visual));
    assert_eq!(source.t0, t0);
    detach_visual_ink(&visual);
    assert!(ink_source().is_none());

    assert!(attach_visual_ink(visual.clone(), t0));
    set_ink(Some(InkSource {
        telemetry: annotate.clone(),
        t0,
    }));
    assert!(!attach_visual_ink(visual.clone(), t0));
    detach_visual_ink(&visual);
    assert!(Arc::ptr_eq(&ink_source().unwrap().telemetry, &annotate));
    set_ink(None);
}

/// The recording capture's ink, laser, and pointer, for the ink overlay to
/// draw: `None` until its engine started, and once it ended.
pub fn ink_source() -> Option<InkSource> {
    INK.lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// Where a recording capture keeps its strokes, and its clock.
#[derive(Clone)]
pub struct InkSource {
    pub telemetry: Arc<SharedCaptureTelemetry>,
    t0: CaptureInstant,
}

impl InkSource {
    /// Now on the strokes' clock: milliseconds since the capture started.
    pub fn now_ms(&self) -> u64 {
        CaptureInstant::now()
            .checked_duration_since(self.t0)
            .unwrap_or_default()
            .as_millis() as u64
    }
}

#[derive(Default)]
pub(super) enum InputState {
    #[default]
    Idle,
    /// Capture started; engine has not attached its input sink yet.
    Starting { bundle: PathBuf },
    /// Engine attached and receiving translated input events.
    Attached(InputTarget),
}

#[cfg(test)]
impl InputState {
    pub(super) fn is_attached(&self) -> bool {
        matches!(self, Self::Attached(_))
    }
}

pub(super) struct InputTarget {
    bundle: PathBuf,
    sink: InputSink,
    t0: CaptureInstant,
    rules: HostedInput,
    /// Told once of the first click, scroll, or stroke
    /// ([`RecordingCapture::worked`]).
    outcomes: Option<SharedOutcomes>,
}

impl LiveInput {
    /// The process's one target and its `capture-input` thread.
    pub(super) fn shared() -> Result<Self> {
        let mut shared = SHARED_INPUT
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(live) = &*shared {
            return Ok(live.clone());
        }
        let live = Self(Arc::default());
        let (sender, received) = mpsc::sync_channel(INPUT_CAPACITY);
        let forward = live.clone();
        thread::Builder::new()
            .name("capture-input".into())
            .spawn(move || forward.forward(received))?;
        let _ = TAP_INPUT.set(sender);
        *shared = Some(live.clone());
        Ok(live)
    }

    pub(super) fn state(&self) -> std::sync::MutexGuard<'_, InputState> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The host started (`Some`) or ended a capture. Always resets drawing so
    /// a key held when a capture ends never leaks into the next capture.
    pub(super) fn recording(&self, bundle: Option<&Path>) {
        let mut state = self.state();
        *state = match bundle {
            Some(bundle) => InputState::Starting {
                bundle: bundle.to_path_buf(),
            },
            None => InputState::Idle,
        };
        set_ink(None);
        TAP_RECORDING.store(false, Ordering::Release);
        drawing::reset();
        let dropped = DROPPED_INPUT.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            tracing::warn!(dropped, "capture input queue was full; dropped input");
        }
    }

    /// The engine for `bundle` started; input flows unless it already ended.
    /// `shift_held` is ⇧ now: left from the chord that started it (⌥⇧S) or
    /// held before it, so it inks only once it came up.
    pub(super) fn attach(
        &self,
        bundle: &Path,
        sink: InputSink,
        t0: CaptureInstant,
        shift_held: bool,
        outcomes: &SharedOutcomes,
    ) {
        let mut state = self.state();
        if !matches!(&*state, InputState::Starting { bundle: current } if current == bundle) {
            return;
        }
        set_ink(Some(InkSource {
            telemetry: sink.telemetry().clone(),
            t0,
        }));
        *state = InputState::Attached(InputTarget {
            bundle: bundle.to_path_buf(),
            sink,
            t0,
            rules: HostedInput::with_shift_held(shift_held),
            outcomes: Some(outcomes.clone()),
        });
        TAP_RECORDING.store(true, Ordering::Release);
        drawing::on_attach();
    }

    pub(super) fn detach(&self, bundle: &Path) {
        let mut state = self.state();
        if matches!(&*state, InputState::Attached(target) if target.bundle == bundle) {
            *state = InputState::Idle;
            set_ink(None);
            TAP_RECORDING.store(false, Ordering::Release);
            drawing::reset();
        }
    }

    /// The `capture-input` thread: the engine's pure input rules turn each
    /// tap event into the event Scrawl's own taps would have sent, on the
    /// capture's clock; the engine then applies its ink and own-window
    /// rules (Hex's windows are this process's).
    pub(super) fn forward(&self, received: Receiver<(CaptureInstant, Tapped)>) {
        let mut pill = CapsulePill::default();
        let mut picker = drawing::Picker::default();
        for (at, tapped) in received {
            // Query capsule window placement outside `self.state()` so OS
            // window-list IPC never stalls `CaptureHost::begin`/`end`, and
            // filter capsule-pill clicks before `picker.pen` can arm pen ink.
            let on_capsule_pill = match &tapped {
                Tapped::Pointer(
                    HostInput::Button {
                        down: true, x, y, ..
                    }
                    | HostInput::Scroll { x, y, .. },
                ) if wants_input() => pill.contains(*x, *y),
                _ => false,
            };
            let mut state = self.state();
            let InputState::Attached(target) = &mut *state else {
                continue;
            };
            let t_ms = at
                .checked_duration_since(target.t0)
                .map_or(0, |since| since.as_millis() as u64);
            let input = match tapped {
                Tapped::Pointer(input) => input,
                #[cfg(target_os = "macos")]
                Tapped::Key { code, flags } => HostInput::Key {
                    name: scrawl_capture::hosted_input::key_name(
                        code,
                        crate::keyboard::command_character,
                    ),
                    modifiers: modifiers(flags),
                },
                // Wayland reports no keys to Hex outside its own windows.
                #[cfg(not(target_os = "macos"))]
                Tapped::Key { .. } => continue,
            };
            let Some(raw_event) = target.rules.translate(t_ms, input) else {
                continue;
            };
            if on_capsule_pill
                && matches!(
                    raw_event,
                    scrawl_capture::capture::InputEvent::ButtonDown { .. }
                        | scrawl_capture::capture::InputEvent::Scroll { .. }
                )
            {
                continue;
            }
            let Some(event) = picker.pen(raw_event) else {
                continue;
            };
            let worked = matches!(
                event,
                scrawl_capture::capture::InputEvent::ButtonDown { .. }
                    | scrawl_capture::capture::InputEvent::Scroll { .. }
            )
            .then(|| {
                target
                    .outcomes
                    .take()
                    .map(|outcomes| (outcomes, target.bundle.clone()))
            })
            .flatten();
            target.sink.send(event);
            drop(state);
            if let Some((outcomes, bundle)) = worked {
                lock(&outcomes).worked(&bundle);
            }
        }
    }
}

/// What the capture host is doing when the capture shortcut goes down.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShortcutActivity {
    Free,
    /// The capsule takes the press ([`CapsuleKey::Shortcut`]): its picker
    /// records what it's on, and its suggestions open the search.
    Capsule,
    Recording {
        elapsed: Duration,
    },
}

/// A capture command from the capsule, for the listener that owns the host.
#[derive(Debug)]
pub enum CaptureControl {
    Scrawl(ScrawlCaptureAction),
    Command(CaptureCommand),
    /// Drawing on or off, or a recording that draws (`hex annotate draw`).
    #[cfg(target_os = "linux")]
    Draw,
    /// A `hex annotate start|stop|cancel|status` that waits for the host's
    /// answer on the sender.
    #[cfg(not(target_os = "macos"))]
    Reply(ScrawlCaptureAction, SyncSender<ControlReply>),
}

/// Hands `control` to the listener without waiting for it.
#[cfg(target_os = "macos")]
pub fn send_to_listener(control: CaptureControl) -> Result<()> {
    use crate::recognition::RecognitionControl;
    let runtime = crate::macos_rune::runtime().ok_or_else(|| eyre!("Hex is starting"))?;
    let (reply, _) = mpsc::sync_channel(1);
    runtime
        .recognition(match control {
            CaptureControl::Scrawl(action) => RecognitionControl::ScrawlCapture { action, reply },
            CaptureControl::Command(command) => {
                RecognitionControl::CaptureCommand { command, reply }
            }
        })
        .map_err(|error| eyre!(error))
}

/// The Linux or Windows listener's queue of capsule commands, while one
/// listens.
#[cfg(not(target_os = "macos"))]
static LISTENER: Mutex<Option<SyncSender<CaptureControl>>> = Mutex::new(None);

/// Hands `control` to the listener without waiting for it.
#[cfg(not(target_os = "macos"))]
pub fn send_to_listener(control: CaptureControl) -> Result<()> {
    LISTENER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .ok_or_else(|| eyre!("Hex is not listening"))?
        .try_send(control)
        .map_err(|_| eyre!("Hex is busy; try again"))?;
    #[cfg(target_os = "linux")]
    crate::linux::dictation::wake();
    Ok(())
}

/// Makes the calling listener the one capsule commands reach.
#[cfg(not(target_os = "macos"))]
pub fn listen_for_controls() -> Receiver<CaptureControl> {
    let (send, receive) = mpsc::sync_channel(16);
    *LISTENER.lock().unwrap_or_else(|error| error.into_inner()) = Some(send);
    receive
}

pub(crate) use hud::owns_bundle as hud_owns_bundle;
#[cfg(test)]
pub(crate) use hud::recording_toggle_control;
pub(crate) use hud::session_for_bundle;

/// Updates the settled capture outcome when a clip's deferred transcript lands.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn update_clip_transcript(bundle: &Path, words: usize, missing: Option<String>) {
    let outcomes = LIVE_OUTCOMES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .upgrade();
    if let Some(outcomes) = outcomes {
        lock(&outcomes).update_transcript_words(bundle, words, missing);
    }
}

/// Toggles independent screen recording from any thread: stops an active
/// recording clip, or starts one on the display under the pointer. An
/// Annotate capture or replay is refused rather than stopped, and the
/// recording feature must be on. Returns whether the command reached the
/// listener; the capture snapshot reports what happened next.
pub fn toggle_screen_recording() -> bool {
    hud::toggle_first(
        crate::app_settings::screen_recording_on,
        hud::toggle_screen_recording,
        || {
            hud::recording_toggle_control(&snapshot())
                .is_some_and(|control| send_to_listener(control).is_ok())
        },
    )
}

impl ShortcutActivity {
    /// What a press asks for on Linux and Windows while nothing records: it
    /// records at once. A press while recording is a tap or a hold, decided
    /// when the key comes up ([`CaptureHost::annotate_up`]).
    #[cfg(not(target_os = "macos"))]
    pub fn on_press(self) -> ShortcutAction {
        match self {
            Self::Free => ShortcutAction::Record,
            Self::Capsule => ShortcutAction::Pick,
            Self::Recording { .. } => ShortcutAction::None,
        }
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// What a capture shortcut event asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShortcutAction {
    None,
    /// The pressed shortcut's keys came up: record the display under the
    /// pointer.
    Record,
    /// Escape while the pressed shortcut's keys were still down: nothing
    /// records.
    Cancel,
    Finish,
    /// The capsule takes the press ([`CapsuleKey::Shortcut`]): the picker
    /// records what it is on, the suggestions open the search.
    Pick,
    #[cfg(target_os = "macos")]
    ReplayBegin,
    #[cfg(target_os = "macos")]
    ReplayFinish,
    #[cfg(target_os = "macos")]
    ReplayCancel,
}

/// The capture shortcut in the listener's input, as Scrawl has it: a fresh
/// press while nothing records arms it, and the capture starts once one of
/// its modifiers comes up, however long it was held, so nothing records
/// while ⌥⇧ is down (⇧ is ink). Escape before then records nothing, and
/// never ends a recording. A press while recording (past
/// [`SHORTCUT_DEBOUNCE`] from the start) is a tap or a hold, told apart when
/// it comes up: a tap finishes, a hold drew ([`annotate_key_up`]).
/// Autorepeats never count.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub struct CaptureShortcut {
    held: Option<u16>,
    armed: Option<crate::app_settings::RuntimeHotkey>,
    /// Pressed while recording, waiting to come up.
    pressed: Option<crate::app_settings::RuntimeHotkey>,
    replay: replay::ReplayShortcut,
}

#[cfg(target_os = "macos")]
impl CaptureShortcut {
    pub fn input(
        &mut self,
        event: crate::suppression::InputEvent,
        hotkeys: crate::app_settings::RuntimeHotkeys,
        activity: ShortcutActivity,
    ) -> ShortcutAction {
        use crate::suppression::InputEvent;
        let replay_free = matches!(activity, ShortcutActivity::Free)
            && self.armed.is_none()
            && self.pressed.is_none();
        match self.replay.input(event, hotkeys, replay_free) {
            replay::ReplayShortcutAction::Begin => return ShortcutAction::ReplayBegin,
            replay::ReplayShortcutAction::Finish => return ShortcutAction::ReplayFinish,
            replay::ReplayShortcutAction::Cancel => return ShortcutAction::ReplayCancel,
            replay::ReplayShortcutAction::None => {}
        }
        // Escape before anything records takes the press back; once a
        // capture records (started some other way), it only disarms: Escape
        // never ends a recording.
        if self.armed.is_some() && event.is_escape_down() {
            self.armed = None;
            return match activity {
                ShortcutActivity::Recording { .. } => ShortcutAction::None,
                _ => ShortcutAction::Cancel,
            };
        }
        match event {
            InputEvent::Key {
                code,
                down: true,
                flags,
            } => {
                if self.held == Some(code) {
                    return ShortcutAction::None;
                }
                let Some(binding) = hotkeys
                    .capture
                    .filter(|binding| binding.matches_key_press(code, flags))
                else {
                    return ShortcutAction::None;
                };
                self.held = Some(code);
                if self.armed.is_some() || self.pressed.is_some() {
                    return ShortcutAction::None;
                }
                match activity {
                    ShortcutActivity::Recording { elapsed } if elapsed < SHORTCUT_DEBOUNCE => {
                        ShortcutAction::None
                    }
                    ShortcutActivity::Recording { .. } => {
                        self.pressed = Some(binding);
                        annotate_key_down();
                        ShortcutAction::None
                    }
                    ShortcutActivity::Capsule => ShortcutAction::Pick,
                    ShortcutActivity::Free => {
                        self.armed = Some(binding);
                        ShortcutAction::None
                    }
                }
            }
            InputEvent::Key {
                code,
                down: false,
                flags,
            } => {
                let key_up = self.held == Some(code);
                if key_up {
                    self.held = None;
                }
                if let Some(binding) = self.pressed
                    && (key_up
                        || (!binding.modifiers.is_empty()
                            && !binding.required_modifiers_down(flags)))
                {
                    return self.release();
                }
                match self.armed {
                    // A shortcut without modifiers records on its key's release.
                    Some(binding) if binding.modifiers.is_empty() && key_up => self.record(),
                    Some(binding)
                        if !binding.modifiers.is_empty()
                            && !binding.required_modifiers_down(flags) =>
                    {
                        self.record()
                    }
                    _ => ShortcutAction::None,
                }
            }
            InputEvent::Flags(flags) => match (self.pressed, self.armed) {
                (Some(binding), _)
                    if !binding.modifiers.is_empty() && !binding.required_modifiers_down(flags) =>
                {
                    self.release()
                }
                (_, Some(binding))
                    if !binding.modifiers.is_empty() && !binding.required_modifiers_down(flags) =>
                {
                    self.record()
                }
                _ => ShortcutAction::None,
            },
            InputEvent::TapDisabled => self.reset(),
            _ => ShortcutAction::None,
        }
    }

    pub(super) fn record(&mut self) -> ShortcutAction {
        self.armed = None;
        ShortcutAction::Record
    }

    /// A press made while recording came up: a tap finishes, a hold drew.
    pub(super) fn release(&mut self) -> ShortcutAction {
        self.pressed = None;
        match annotate_key_up() {
            KeyUp::Tap => ShortcutAction::Finish,
            KeyUp::Drew | KeyUp::Unpressed => ShortcutAction::None,
        }
    }

    /// Pressed, waiting for its keys to come up: Escape is the shortcut's.
    pub fn armed(&self) -> bool {
        self.armed.is_some()
    }

    /// Whether Hex's tap keeps Escape from the app for captures: only for
    /// this press before it records, and for the capsule's picker. (An open
    /// list takes Escape at the session tap.) A recording capture never
    /// takes it, and a send's Undo is a click.
    pub fn takes_escape(&self) -> bool {
        self.armed() || wants_escape() || drawing() || self.replay.takes_escape()
    }

    /// Forgets a held key whose release the listener will not see, as while
    /// shortcuts are suspended, so the next press counts; an armed press
    /// records nothing, and an interrupted replay hold cancels narration.
    pub fn reset(&mut self) -> ShortcutAction {
        self.held = None;
        self.armed = None;
        let replay_cancelled = self.replay.reset();
        if self.pressed.take().is_some() {
            annotate_key_up();
        }
        if replay_cancelled {
            ShortcutAction::ReplayCancel
        } else {
            ShortcutAction::None
        }
    }
}
