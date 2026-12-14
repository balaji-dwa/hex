use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use color_eyre::eyre::{Result, eyre};

#[cfg(test)]
use crate::app_settings::HotkeyBinding;
use crate::app_settings::{
    FUNCTION_KEY_MASK, HOTKEY_MODIFIERS_MASK, RuntimeHotkey, RuntimeHotkeys,
};
use crate::audio::CaptureInstant;
use crate::continuation::InputActivity;
use crate::dictation::{BOTH_SIDES_WINDOW, DOUBLE_TAP_WINDOW, MINIMUM_HOLD_DURATION};

pub(crate) mod dictation_key;
mod hotkey;
pub(crate) mod physical_keys;
pub(crate) mod secure_input;
mod session;
mod tap;
pub use hotkey::{DictationHotkey, HotkeyAction};
use session::*;
use tap::*;

const ESCAPE_KEY_CODE: u16 = 53;
/// Caps Lock's key code. CoreGraphics reports it as held for as long as it is
/// toggled on, so it never makes a keyboard non-neutral.
const CAPS_LOCK_KEY_CODE: u16 = 57;
/// Power / Touch ID virtual key code (`0x7F`). macOS can leave it reading as
/// held in both CoreGraphics event sources after a lock/sleep wake, so it
/// never counts as a held keyboard key.
const POWER_KEY_CODE: u16 = 127;
/// The key code the Globe (Fn) key reports in its own key events.
const GLOBE_KEY_CODE: u16 = 179;
/// The key code a flags change carries when no key made it: macOS sends one
/// beside Mission Control (F3), sometimes with the Fn flag set mid-gesture.
const NO_KEY_CODE: u16 = 0;

const EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const EVENT_LEFT_MOUSE_UP: u32 = 2;
const EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const EVENT_RIGHT_MOUSE_UP: u32 = 4;
const EVENT_KEY_DOWN: u32 = 10;
const EVENT_KEY_UP: u32 = 11;
const EVENT_FLAGS_CHANGED: u32 = 12;
const EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const EVENT_OTHER_MOUSE_UP: u32 = 26;
const EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
const EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;
const MOUSE_EVENT_BUTTON_NUMBER: u32 = 3;
#[cfg(hex_capture)]
const EVENT_MOUSE_MOVED: u32 = 5;
#[cfg(hex_capture)]
const EVENT_SCROLL_WHEEL: u32 = 22;
const KEYBOARD_EVENT_AUTOREPEAT: u32 = 8;
#[cfg(hex_capture)]
const SCROLL_WHEEL_DELTA_AXIS_1: u32 = 11;
#[cfg(hex_capture)]
const SCROLL_WHEEL_DELTA_AXIS_2: u32 = 12;
const EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = u32::MAX - 1;
const EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = u32::MAX;
const KEYBOARD_EVENT_KEYCODE: u32 = 9;
const EVENT_SOURCE_USER_DATA: u32 = 42;

// Assistive keyboards inject downstream of HID; observe them alongside hardware input.
const ANNOTATED_SESSION_EVENT_TAP: u32 = 2;
// macOS's own symbolic hot keys are matched in the window server before the
// app and before an annotated-session tap; only a session tap still sees them.
const SESSION_EVENT_TAP: u32 = 1;
// Another app's global shortcut (Carbon hotkeys such as a window manager's
// Option-1) consumes its key before the session, so only HID sees that press.
const HID_EVENT_TAP: u32 = 0;
const HEAD_INSERT_EVENT_TAP: u32 = 0;
const DEFAULT_EVENT_TAP: u32 = 0;
const LISTEN_ONLY_EVENT_TAP: u32 = 1;
const HID_SYSTEM_STATE: u32 = 1;
const COMBINED_SESSION_STATE: u32 = 0;
const STALE_KEY_NEUTRAL_DURATION: Duration = Duration::from_millis(100);
/// A held key repeats well within this (macOS's slowest repeat setting is
/// under 2 s), so a tracked key with no key event for this long is not held,
/// even when both system key states still read it down (#1008).
const TRACKED_KEY_REPEAT_TIMEOUT: Duration = Duration::from_secs(5);
const PHYSICAL_KEY_DOWN_HISTORY: usize = 8;

type EventRef = *mut c_void;
type EventTapCallback = unsafe extern "C" fn(
    proxy: *mut c_void,
    event_type: u32,
    event: EventRef,
    user_info: *mut c_void,
) -> EventRef;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceFlagsState(state_id: u32) -> u64;
    fn CGEventSourceKeyState(state_id: u32, key: u16) -> bool;
    fn CGEventSourceButtonState(state_id: u32, button: u32) -> bool;
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: EventTapCallback,
        user_info: *mut c_void,
    ) -> *mut c_void;
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    fn CGEventTapIsEnabled(tap: *mut c_void) -> bool;
    fn CGEventGetFlags(event: EventRef) -> u64;
    fn CGEventGetTimestamp(event: EventRef) -> u64;
    fn CGEventGetIntegerValueField(event: EventRef, field: u32) -> i64;
    fn CGEventGetLocation(event: EventRef) -> CgPoint;
    #[cfg(hex_capture)]
    fn CGEventKeyboardGetUnicodeString(
        event: EventRef,
        max_length: usize,
        actual_length: *mut usize,
        buffer: *mut u16,
    );
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CgPoint {
    x: f64,
    y: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: *mut c_void,
        order: isize,
    ) -> *mut c_void;
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRemoveSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: *mut c_void);
    fn CFRunLoopTimerCreate(
        allocator: *const c_void,
        fire_date: f64,
        interval: f64,
        flags: usize,
        order: isize,
        callout: unsafe extern "C" fn(timer: *mut c_void, info: *mut c_void),
        context: *mut RunLoopTimerContext,
    ) -> *mut c_void;
    fn CFRunLoopAddTimer(run_loop: *mut c_void, timer: *mut c_void, mode: *const c_void);
    fn CFRunLoopTimerInvalidate(timer: *mut c_void);
    fn CFAbsoluteTimeGetCurrent() -> f64;
    fn CFMachPortIsValid(port: *mut c_void) -> u8;
    fn CFMachPortInvalidate(port: *mut c_void);
    fn CFRelease(value: *const c_void);
    static kCFRunLoopCommonModes: *const c_void;
}

#[repr(C)]
struct RunLoopTimerContext {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}

#[derive(Clone, Copy, Debug)]
pub enum InputEvent {
    Flags(u64),
    Key {
        code: u16,
        down: bool,
        flags: u64,
    },
    /// A key press seen at the HID level. It only signals a chord: the session
    /// `Key` events, when they arrive, remain the source of key state.
    PhysicalKeyDown {
        code: u16,
        timing: HidTiming,
    },
    MouseDown,
    TapDisabled,
}

/// How a HID-tap timestamp was read, kept only for diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HidTiming {
    pub raw: u64,
    pub clock: HidClock,
    /// When the tap callback ran.
    pub received_at: CaptureInstant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HidClock {
    MachTicks,
    Nanos,
    /// Neither reading was recent, so the event took its arrival time.
    Arrival,
}

impl HidClock {
    fn as_str(self) -> &'static str {
        match self {
            Self::MachTicks => "mach",
            Self::Nanos => "nanos",
            Self::Arrival => "arrival",
        }
    }
}

/// What ended a press as a chord before it became a dictation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscardCause {
    Key,
    HidKey,
    Mouse,
    ExtraModifier,
}

impl DiscardCause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::HidKey => "hid-key",
            Self::Mouse => "mouse",
            Self::ExtraModifier => "extra-modifier",
        }
    }
}

impl InputEvent {
    pub fn is_escape_down(self) -> bool {
        matches!(
            self,
            Self::Key {
                code: ESCAPE_KEY_CODE,
                down: true,
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ObservedInputEvent {
    sequence: u64,
    pub event: InputEvent,
    pub capture_at: CaptureInstant,
}

#[derive(Clone, Default)]
pub struct PendingInputEvents(Arc<Mutex<VecDeque<(u64, CaptureInstant)>>>);

impl PendingInputEvents {
    #[cfg(test)]
    pub fn with_pending_for_test(at: CaptureInstant) -> (Self, impl FnOnce()) {
        let pending = Self::default();
        pending.push(0, at);
        let acknowledge = pending.clone();
        (pending, move || acknowledge.acknowledge(0))
    }

    pub fn oldest(&self) -> Option<CaptureInstant> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .front()
            .map(|(_, at)| *at)
    }

    fn push(&self, sequence: u64, at: CaptureInstant) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push_back((sequence, at));
    }

    fn acknowledge(&self, sequence: u64) {
        let mut pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if pending.front().is_some_and(|(next, _)| *next == sequence) {
            pending.pop_front();
        }
    }
}

/// Extra keys the session tap keeps from the app in front besides Hex's
/// always-bound shortcuts. Published as one policy so Escape and Toggle's
/// cancel shortcut cannot disagree across a listener pass, and a programmatic
/// dictation claims neither.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TapPolicy {
    /// No extra keys claimed (idle, or a programmatic dictation owns input).
    #[default]
    None,
    /// Extra keys claimed by an active capture or dictation.
    Claim {
        /// Keep Escape from the app in front (held Hold dictation past the
        /// hold threshold, Annotate's pre-start shortcut / picker, or a YOLO
        /// mode Return that Escape would cancel).
        takes_escape: bool,
        /// Keep the recording machine's cancel shortcut from the app in front.
        cancel: Option<RuntimeHotkey>,
        /// Claim the cancel key by its key alone, with the trigger's own
        /// modifiers still down: a held capture under Labs › Cancel in any
        /// mode.
        cancel_by_key: bool,
    },
}

impl TapPolicy {
    /// The policy for one listener pass. While a programmatic dictation
    /// records, the listener ignores every key so Escape and cancel keys stay
    /// with the owner app. `yolo_return_pending` keeps an Escape meant to
    /// cancel Labs › YOLO mode's Return out of the app in front.
    /// `held_cancel` is the cancel key a held capture takes with the
    /// trigger's modifiers still down.
    pub fn for_listener(
        programmatic: bool,
        capture_escape: bool,
        held_dictation_escape: bool,
        yolo_return_pending: bool,
        recording_cancel: Option<RuntimeHotkey>,
        held_cancel: Option<RuntimeHotkey>,
    ) -> Self {
        if programmatic {
            return Self::None;
        }
        let takes_escape = capture_escape || held_dictation_escape || yolo_return_pending;
        if !takes_escape && recording_cancel.is_none() {
            Self::None
        } else {
            Self::Claim {
                takes_escape,
                cancel: recording_cancel,
                cancel_by_key: held_cancel.is_some(),
            }
        }
    }

    pub fn takes_escape(self) -> bool {
        matches!(
            self,
            Self::Claim {
                takes_escape: true,
                ..
            }
        )
    }

    pub fn cancel(self) -> Option<RuntimeHotkey> {
        match self {
            Self::None => None,
            Self::Claim { cancel, .. } => cancel,
        }
    }

    /// Whether the cancel key is claimed by its key alone: a held capture
    /// under Labs › Cancel in any mode.
    pub fn cancel_by_key(self) -> bool {
        match self {
            Self::None => false,
            Self::Claim { cancel_by_key, .. } => cancel_by_key,
        }
    }
}

pub struct InputMonitor {
    pub events: Receiver<ObservedInputEvent>,
    pub activity: InputActivity,
    pending: PendingInputEvents,
    policy: Arc<Mutex<TapPolicy>>,
    run_loop: Arc<AtomicPtr<c_void>>,
    worker: Option<JoinHandle<()>>,
    /// Held only so dropping the input monitor stops the HID tracker.
    _physical_keys: Option<physical_keys::PhysicalKeyMonitor>,
}

pub struct PendingInputAcknowledgement<'a> {
    pending: &'a PendingInputEvents,
    sequence: u64,
}

impl Drop for PendingInputAcknowledgement<'_> {
    fn drop(&mut self) {
        self.pending.acknowledge(self.sequence);
    }
}

impl InputActivity {
    fn observe(&self, input: InputEvent, suppressed: bool) {
        if !suppressed
            && matches!(
                input,
                InputEvent::Key { down: true, .. } | InputEvent::MouseDown
            )
        {
            self.invalidate();
        }
    }
}

impl InputMonitor {
    pub fn start() -> Result<Self> {
        let (sender, events) = mpsc::channel::<ObservedInputEvent>();
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let activity = InputActivity::default();
        let tap_activity = activity.clone();
        let run_loop = Arc::new(AtomicPtr::new(ptr::null_mut()));
        let tap_run_loop = run_loop.clone();
        let policy = Arc::new(Mutex::new(TapPolicy::None));
        let tap_policy = policy.clone();
        let pending = PendingInputEvents::default();
        let tap_pending = pending.clone();
        let worker = thread::spawn(move || {
            run_event_tap(
                sender,
                tap_activity,
                tap_policy,
                tap_pending,
                tap_run_loop,
                ready_sender,
            )
        });
        ready_receiver
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| eyre!("timed out starting the keyboard event tap"))??;
        // Raw HID values sit below macOS's keyboard filter, which rewrites a
        // Caps Lock remapped to Control as Right Control. A failure only
        // leaves the tracker inactive; the tap keeps working.
        let physical_keys = physical_keys::PhysicalKeyMonitor::start();
        Ok(Self {
            events,
            activity,
            pending,
            policy,
            run_loop,
            worker: Some(worker),
            _physical_keys: physical_keys,
        })
    }

    /// Updates what extra keys (Escape, Toggle's cancel shortcut) the session
    /// tap keeps from the app in front.
    pub fn set_tap_policy(&self, policy: TapPolicy) {
        *self
            .policy
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = policy;
    }

    pub fn pending_events(&self) -> PendingInputEvents {
        self.pending.clone()
    }

    pub fn acknowledge_after(&self, event: ObservedInputEvent) -> PendingInputAcknowledgement<'_> {
        PendingInputAcknowledgement {
            pending: &self.pending,
            sequence: event.sequence,
        }
    }
}

impl Drop for InputMonitor {
    fn drop(&mut self) {
        let run_loop = self.run_loop.load(Ordering::Acquire);
        if !run_loop.is_null() {
            // SAFETY: Core Foundation run loops may be stopped from any thread.
            unsafe { CFRunLoopStop(run_loop) };
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// The current AlphaShift bit, used to seed Caps Lock dictation's tap state
/// when its lab turns on.
pub(crate) fn alpha_shift_now() -> bool {
    // SAFETY: a read-only CoreGraphics state query.
    (unsafe { CGEventSourceFlagsState(COMBINED_SESSION_STATE) }
        & crate::caps_lock_dictation::ALPHA_SHIFT_MASK)
        != 0
}

const LEFT_OPTION_KEY_CODE: u16 = 58;
const RIGHT_OPTION_KEY_CODE: u16 = 61;

/// Whether only Option is held (no Shift, Command, Control, or non-Option key),
/// so shortcuts like ⌥⇧V, ⌥⇧S, ⌥←, and Option-typed accents never trigger peek.
fn option_alone_with(flags: u64, mut key_down: impl FnMut(u16) -> bool) -> bool {
    (flags & NEUTRAL_BLOCKING_MODIFIERS) == crate::app_settings::OPTION_KEY_MASK
        && held_key_with(|code| {
            code != LEFT_OPTION_KEY_CODE && code != RIGHT_OPTION_KEY_CODE && key_down(code)
        })
        .is_none()
}

/// Read-only observation: true only while Option is held by itself.
pub(crate) fn option_alone_held_now() -> bool {
    if crate::rune_ui::labs::slippy::hud::chord_active() {
        return false;
    }
    // SAFETY: a read-only CoreGraphics state query.
    let flags = unsafe { CGEventSourceFlagsState(COMBINED_SESSION_STATE) };
    option_alone_with(flags, input_is_held)
}

/// The modifier flags that keep a keyboard from reading neutral. Caps Lock's
/// alpha shift is a toggle rather than a hold, and arrow-key metadata can
/// leave SecondaryFn set after release, which `recover_stale_keys_with`
/// ignores too once its own modifier history says Fn is up. The pause has no
/// such history, so it ignores that bit whenever it is set.
const NEUTRAL_BLOCKING_MODIFIERS: u64 = HOTKEY_MODIFIERS_MASK
    & !crate::app_settings::FUNCTION_KEY_MASK
    & !crate::caps_lock_dictation::ALPHA_SHIFT_MASK;

/// The first keyboard key code that reads as held, Caps Lock and Power/Touch ID aside.
fn held_key_with(mut key_down: impl FnMut(u16) -> bool) -> Option<u16> {
    (0..128u16).find(|&code| code != CAPS_LOCK_KEY_CODE && code != POWER_KEY_CODE && key_down(code))
}

/// Whether a keyboard reporting `flags` and `key_down` reads as neutral: no
/// modifier is down and no key is held. Split from the CoreGraphics reads so
/// the rule is testable without a keyboard.
fn neutral_with(mut flags: impl FnMut() -> u64, key_down: impl FnMut(u16) -> bool) -> bool {
    flags() & NEUTRAL_BLOCKING_MODIFIERS == 0 && held_key_with(key_down).is_none()
}

/// Whether no keyboard key or modifier reads as held, with the physical
/// keyboard's own state agreeing. Labs › Pause from menu bar waits for this
/// before its shortcuts go live again, so a key held while Resume is chosen
/// can never start a capture.
pub(crate) fn keyboard_is_neutral() -> bool {
    // SAFETY: a read-only CoreGraphics state query.
    neutral_with(
        || unsafe { CGEventSourceFlagsState(HID_SYSTEM_STATE) },
        input_is_held,
    )
}

/// Whether the middle mouse button reads as held now (Labs › Middle mouse
/// dictation checks before a long press counts).
pub(crate) fn middle_button_down() -> bool {
    crate::app_settings::HotkeyKey::mouse_code(crate::middle_mouse_dictation::MIDDLE_BUTTON)
        .is_some_and(input_is_held)
}

/// The first key code that reads as held: what a pending resume is still
/// waiting for, for its one slow warning.
pub(crate) fn held_key_code() -> Option<u16> {
    held_key_with(input_is_held)
}

/// The listener's input channel. The taps' thread and, under Secure Event
/// Input, the main thread's Carbon hotkeys ([`secure_input`]) both send
/// through it; the lock keeps the pending queue in the channel's order.
struct InputSink {
    sender: Mutex<Sender<ObservedInputEvent>>,
    pending: PendingInputEvents,
    next_sequence: AtomicU64,
}

impl InputSink {
    fn new(sender: Sender<ObservedInputEvent>, pending: PendingInputEvents) -> Self {
        Self {
            sender: Mutex::new(sender),
            pending,
            next_sequence: AtomicU64::new(0),
        }
    }

    /// False once the listener is gone.
    fn send(&self, event: InputEvent, capture_at: CaptureInstant) -> bool {
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let sequence = self.next_sequence.fetch_add(1, Ordering::Relaxed);
        self.pending.push(sequence, capture_at);
        let sent = sender
            .send(ObservedInputEvent {
                sequence,
                event,
                capture_at,
            })
            .is_ok();
        if !sent {
            self.pending.acknowledge(sequence);
        }
        sent
    }
}

struct EventTapContext {
    sink: Arc<InputSink>,
    activity: InputActivity,
    policy: Arc<Mutex<TapPolicy>>,
    key_tap: AtomicPtr<c_void>,
    observation_tap: AtomicPtr<c_void>,
    physical_tap: AtomicPtr<c_void>,
    /// Labs › Microphone key alone's tap, present only while its lab is on.
    dictation_key_tap: AtomicPtr<c_void>,
    /// The microphone key's presses the session tap took, with their releases.
    microphone_key: Mutex<crate::app_settings::MicrophoneKey>,
    shortcut_suppression: Mutex<ShortcutSuppression>,
    /// Whether the session tap's last flags change held Fn.
    function_held: AtomicBool,
}

fn send_input(context: &EventTapContext, event: InputEvent, capture_at: CaptureInstant) -> bool {
    let sent = context.sink.send(event, capture_at);
    if !sent {
        // SAFETY: The callback runs on the event-tap thread's run loop.
        unsafe { CFRunLoopStop(CFRunLoopGetCurrent()) };
    }
    sent
}

#[derive(Default)]
struct ShortcutSuppression {
    // Repeats and releases keep the original press's suppression decision.
    key_presses: HashMap<u16, bool>,
}

impl ShortcutSuppression {
    fn tracked_mouse_release(&self, button: u16, flags: u64) -> Option<InputEvent> {
        let code = crate::app_settings::HotkeyKey::mouse_code(button)?;
        self.key_presses
            .contains_key(&code)
            .then_some(InputEvent::Key {
                code,
                down: false,
                flags,
            })
    }

    fn suppresses_mouse_drag(&self, button: u16) -> bool {
        crate::app_settings::HotkeyKey::mouse_code(button)
            .and_then(|code| self.key_presses.get(&code))
            .copied()
            .unwrap_or(false)
    }

    fn reset(&mut self) {
        self.key_presses.clear();
    }

    /// Whether the tap keeps `input` from the app in front: Hex's shortcuts,
    /// Escape while Hex takes it, and `hotkeys.cancel`, which the caller
    /// leaves set only while a recording runs. `hotkeys.cancel_any_mode` also
    /// claims the cancel key by its key alone, for a held capture whose
    /// trigger's modifiers are still down.
    fn process_all(
        &mut self,
        input: InputEvent,
        hotkeys: RuntimeHotkeys,
        delivered: bool,
        takes_escape: bool,
    ) -> bool {
        let bindings = hotkeys.all();
        match input {
            InputEvent::Key {
                code,
                down: true,
                flags,
            } => *self.key_presses.entry(code).or_insert_with(|| {
                delivered
                    && ((code == ESCAPE_KEY_CODE && takes_escape)
                        || bindings
                            .iter()
                            .flatten()
                            .chain(hotkeys.cancel.iter())
                            .any(|hotkey| hotkey.matches_key_press(code, flags))
                        || (hotkeys.cancel_any_mode
                            && hotkeys
                                .cancel
                                .is_some_and(|cancel| cancel.key_code == Some(code))))
            }),
            InputEvent::Key {
                code, down: false, ..
            } => self.key_presses.remove(&code).unwrap_or(false),
            _ => false,
        }
    }

    #[cfg(test)]
    fn process(
        &mut self,
        input: InputEvent,
        paste_key_code: u16,
        hotkey: RuntimeHotkey,
        delivered: bool,
    ) -> bool {
        let mut paste_last = HotkeyBinding::paste_last_default().runtime();
        paste_last.key_code = Some(paste_key_code);
        self.process_all(
            input,
            RuntimeHotkeys {
                dictation: hotkey,
                paste_last: Some(paste_last),
                ..RuntimeHotkeys::default()
            },
            delivered,
            false,
        )
    }
}

fn paste_action(input: InputEvent, hotkeys: RuntimeHotkeys) -> Option<HotkeyAction> {
    let InputEvent::Key {
        code,
        down: true,
        flags,
    } = input
    else {
        return None;
    };
    hotkeys
        .paste_last
        .filter(|binding| binding.matches_key_press(code, flags))
        .map(|_| HotkeyAction::PasteLast)
}

/// Labs › Model switch shortcut, matched like Paste Last: its press is Hex's
/// and nothing else acts on it.
fn model_switch_action(input: InputEvent, hotkeys: RuntimeHotkeys) -> Option<HotkeyAction> {
    let InputEvent::Key {
        code,
        down: true,
        flags,
    } = input
    else {
        return None;
    };
    hotkeys
        .model_switch
        .filter(|binding| binding.matches_key_press(code, flags))
        .map(|_| HotkeyAction::ModelSwitch)
}

/// Labs › Meeting shortcut, matched like Paste Last: its press is Hex's and
/// toggles meeting recording.
fn meeting_action(input: InputEvent, hotkeys: RuntimeHotkeys) -> Option<HotkeyAction> {
    let InputEvent::Key {
        code,
        down: true,
        flags,
    } = input
    else {
        return None;
    };
    hotkeys
        .meeting
        .filter(|binding| binding.matches_key_press(code, flags))
        .map(|_| HotkeyAction::Meeting)
}

#[cfg(test)]
fn paste_action_on(input: InputEvent, paste_key_code: u16) -> Option<HotkeyAction> {
    let mut hotkeys = RuntimeHotkeys::default();
    if let Some(binding) = &mut hotkeys.paste_last {
        binding.key_code = Some(paste_key_code);
    }
    paste_action(input, hotkeys)
}
