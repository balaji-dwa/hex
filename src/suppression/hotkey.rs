//! The dictation shortcut state machine: hold, double-tap lock, Toggle,
//! chord discards, stale-key recovery, and the chord breaker.

mod helpers;
mod process;

use self::helpers::{
    MODIFIER_SIDE_MASKS, is_return_key, modifier_mask, trigger_is_physically_down,
};
use super::*;

use crate::caps_lock_dictation::{CapsAction, CapsState, press_action};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HotkeyAction {
    Start,
    Finish,
    Discard(DiscardCause),
    /// Hex ended the recording: its input was lost or suspended.
    Cancel,
    /// A cancel shortcut discarded the recording: Toggle's, an extra row's,
    /// or Escape while a Hold capture is held.
    CancelShortcut,
    PasteLast,
    PlannerSteps,
    /// Labs › Model switch shortcut: swap the dictation model with the saved
    /// other one. It records nothing and ends no capture.
    ModelSwitch,
    /// Labs › Meeting shortcut: start or stop recording a meeting.
    Meeting,
}

impl HotkeyAction {
    pub fn discard_cause(self) -> Option<DiscardCause> {
        match self {
            Self::Discard(cause) => Some(cause),
            _ => None,
        }
    }
}

#[derive(Debug)]
enum State {
    Idle {
        // The last Recording release, kept only while double-tap lock may
        // still pair the next press with it.
        last_release_at: Option<CaptureInstant>,
    },
    FirstTapPressed {
        started_at: CaptureInstant,
    },
    AwaitingSecondTap {
        released_at: CaptureInstant,
    },
    SecondTapPressed {
        first_released_at: CaptureInstant,
    },
    Recording {
        started_at: CaptureInstant,
        previous_release: Option<CaptureInstant>,
    },
    Locked,
    Dirty,
}

impl State {
    const IDLE: Self = Self::Idle {
        last_release_at: None,
    };

    /// A double-tap-only gesture that has not yet locked.
    fn is_pending_gesture(&self) -> bool {
        matches!(
            self,
            Self::FirstTapPressed { .. }
                | Self::AwaitingSecondTap { .. }
                | Self::SecondTapPressed { .. }
        )
    }
}

/// Modifier changes seen since the keyboard last reported no modifiers.
#[derive(Clone, Copy)]
struct ModifierHistory {
    flags: u64,
    flags_at: CaptureInstant,
    since_neutral: u64,
    neutral_at: Option<CaptureInstant>,
}

impl ModifierHistory {
    /// No evidence, and none from events stamped before `at`.
    const fn reset(at: CaptureInstant) -> Self {
        Self {
            flags: 0,
            flags_at: at,
            since_neutral: 0,
            neutral_at: None,
        }
    }
}

/// Live keyboard state, read only by the stale-press check.
#[derive(Clone, Copy)]
struct PhysicalKeyboard {
    flags: fn() -> u64,
    key_down: fn(u16) -> bool,
}

impl PhysicalKeyboard {
    // Same source as `recover_stale_keys`. Unit tests never read the real
    // keyboard (see `trigger_is_physically_down`); their default reads as
    // everything up, so every test can take the fast path.
    const SESSION: Self = if cfg!(test) {
        Self {
            flags: || 0,
            key_down: |_| false,
        }
    } else {
        Self {
            // SAFETY: Read-only queries of a documented event-source state.
            flags: || unsafe { CGEventSourceFlagsState(COMBINED_SESSION_STATE) },
            key_down: input_is_held,
        }
    };
}

/// Labs › Tap or hold. Unit tests never read the saved Labs switches; they
/// turn it on per machine.
const TAP_OR_HOLD: fn() -> bool = if cfg!(test) {
    || false
} else {
    crate::labs::tap_or_hold
};

/// Labs › Double-tap Option, Command, or Globe. Unit tests turn it on per machine,
/// as they do Tap or hold.
const DOUBLE_TAP_MODIFIERS: fn() -> bool = if cfg!(test) {
    || false
} else {
    crate::labs::double_tap_modifiers
};

/// Labs › Hold through other keys. Unit tests turn it on per machine, as they
/// do Tap or hold.
const HOLD_THROUGH_KEYS: fn() -> bool = if cfg!(test) {
    || false
} else {
    crate::labs::hold_through_keys
};

/// Keys and modifier sides currently tracked as held down, with when each went
/// down. Kept together so every clear resets keys and modifier sides alike.
#[derive(Default)]
struct HeldKeys {
    keys: HashMap<u16, CaptureInstant>,
    sides: HashMap<u64, CaptureInstant>,
}

impl HeldKeys {
    fn clear(&mut self) {
        self.keys.clear();
        self.sides.clear();
    }

    fn clear_sides(&mut self) {
        self.sides.clear();
    }

    fn update_sides(&mut self, flags: u64, at: CaptureInstant) {
        for mask in MODIFIER_SIDE_MASKS {
            if flags & mask == 0 {
                self.sides.remove(&mask);
            } else {
                self.sides.entry(mask).or_insert(at);
            }
        }
    }

    fn recover(&mut self, sampled_flags: u64) {
        self.keys.clear();
        self.sides.retain(|&mask, _| sampled_flags & mask != 0);
    }

    /// Records a key press at `at`; returns `true` when the key was not already
    /// tracked as down.
    fn press(&mut self, code: u16, at: CaptureInstant) -> bool {
        let fresh = !self.keys.contains_key(&code);
        self.keys
            .entry(code)
            .and_modify(|down_at| *down_at = (*down_at).max(at))
            .or_insert(at);
        fresh
    }

    fn release(&mut self, code: u16) {
        self.keys.remove(&code);
    }

    fn retain_keys(&mut self, mut keep: impl FnMut(&u16) -> bool) {
        self.keys.retain(|code, _| keep(code));
    }

    fn contains_key(&self, code: u16) -> bool {
        self.keys.contains_key(&code)
    }

    fn keys_empty(&self) -> bool {
        self.keys.is_empty()
    }

    fn key_count(&self) -> usize {
        self.keys.len()
    }

    fn key_codes(&self) -> impl Iterator<Item = &u16> {
        self.keys.keys()
    }

    fn key_down_at(&self, code: u16) -> Option<CaptureInstant> {
        self.keys.get(&code).copied()
    }

    fn side_down_at(&self, mask: u64) -> Option<CaptureInstant> {
        self.sides.get(&mask).copied()
    }
}

pub struct DictationHotkey {
    state: State,
    held: HeldKeys,
    double_tap_enabled: bool,
    double_tap_only: bool,
    /// Press to start, press again to finish: releasing locks the capture.
    toggle: bool,
    /// Cancel works in every trigger mode, not only under Toggle: an extra
    /// dictation shortcut has its own mode and always takes its cancel key.
    cancel_in_any_mode: bool,
    /// A held capture takes the cancel shortcut by its key alone, with the
    /// trigger's modifiers still down (Labs › Cancel in any mode).
    cancel_by_key_while_held: bool,
    /// Labs › Middle mouse dictation: Escape cancels this machine's
    /// hands-free capture in every trigger mode, and the tap keeps it from
    /// the app in front.
    escape_cancels_lock: bool,
    /// Labs › Tap or hold, read at each Toggle release: a press held past
    /// the hold threshold finishes on release instead of locking.
    tap_or_hold: fn() -> bool,
    /// Labs › Double-tap Option, Command, or Globe, read as the mode is applied: a
    /// modifier-only binding may start a double-tap-only capture.
    double_tap_modifiers: fn() -> bool,
    /// Labs › Hold through other keys, read as a key joins a held
    /// modifier-only capture: a second or more in, the key is the app's, not a
    /// chord.
    hold_through_keys: fn() -> bool,
    /// When this machine's capture started, and a cancel press waiting for
    /// its second.
    cancel_confirm: crate::dictation::cancel_confirm::CancelConfirm,
    binding: RuntimeHotkey,
    /// Toggle's cancel shortcut; `None` in Hold mode.
    cancel: Option<RuntimeHotkey>,
    ignore_before: Option<CaptureInstant>,
    stale_keys_neutral_since: Option<CaptureInstant>,
    recovery_ignore_through: Option<CaptureInstant>,
    recovery_updated_keys: HashSet<u16>,
    // Fn evidence comes only from modifier events; None marks a blind period.
    // The timestamp prevents delayed events from restoring invalidated evidence.
    function_modifier: (CaptureInstant, Option<bool>),
    // Recent HID key presses, which another app's shortcut may have hidden.
    physical_key_downs: VecDeque<(CaptureInstant, u16, HidTiming)>,
    // When the held modifier-only press Hex owns is due its chord breaker.
    chord_break_at: Option<CaptureInstant>,
    modifier_history: ModifierHistory,
    physical: PhysicalKeyboard,
}

impl DictationHotkey {
    pub fn new(now: CaptureInstant, double_tap_enabled: bool, binding: RuntimeHotkey) -> Self {
        Self::with_binding(
            trigger_is_physically_down(binding),
            now,
            double_tap_enabled,
            binding,
        )
    }

    pub(crate) fn with_binding(
        trigger_down: bool,
        now: CaptureInstant,
        double_tap_enabled: bool,
        binding: RuntimeHotkey,
    ) -> Self {
        Self {
            state: if trigger_down {
                State::Recording {
                    started_at: now,
                    previous_release: None,
                }
            } else {
                State::IDLE
            },
            held: HeldKeys::default(),
            double_tap_enabled,
            double_tap_only: false,
            toggle: false,
            cancel_in_any_mode: false,
            cancel_by_key_while_held: false,
            escape_cancels_lock: false,
            tap_or_hold: TAP_OR_HOLD,
            double_tap_modifiers: DOUBLE_TAP_MODIFIERS,
            hold_through_keys: HOLD_THROUGH_KEYS,
            cancel_confirm: Default::default(),
            binding,
            cancel: None,
            ignore_before: None,
            stale_keys_neutral_since: None,
            recovery_ignore_through: None,
            recovery_updated_keys: HashSet::new(),
            function_modifier: (CaptureInstant::ZERO, None),
            physical_key_downs: VecDeque::new(),
            chord_break_at: None,
            modifier_history: ModifierHistory::reset(CaptureInstant::ZERO),
            physical: PhysicalKeyboard::SESSION,
        }
    }

    pub fn is_recording(&self) -> bool {
        matches!(self.state, State::Recording { .. } | State::Locked)
    }

    /// True when this shortcut is bare Option in Hold mode (not Toggle), so
    /// Slippy HUD defers the start tone until the hold registers.
    pub fn is_bare_option_hold(&self) -> bool {
        let m = self.binding.modifiers;
        !self.toggle
            && self.binding.key_code.is_none()
            && m.option.is_some()
            && m.control.is_none()
            && m.shift.is_none()
            && m.command.is_none()
            && !m.function
    }

    /// True when this shortcut is bare Fn in Hold mode (not Toggle), so Slippy
    /// HUD's Option+Fn chord defers the start tone until the hold registers.
    pub fn is_bare_function_hold(&self) -> bool {
        let m = self.binding.modifiers;
        !self.toggle
            && self.binding.key_code.is_none()
            && m.function
            && m.option.is_none()
            && m.control.is_none()
            && m.shift.is_none()
            && m.command.is_none()
    }

    /// The cancel shortcut this machine acts on now: only while it records,
    /// in Toggle mode or as an extra row.
    pub fn recording_cancel(&self) -> Option<RuntimeHotkey> {
        (self.is_recording() && (self.toggle || self.cancel_in_any_mode))
            .then_some(self.cancel)
            .flatten()
    }

    /// Whether a key press is the cancel shortcut: exactly, or by its key
    /// alone while a held capture has the trigger's modifiers down (Labs ›
    /// Cancel in any mode).
    fn cancel_pressed(&self, cancel: RuntimeHotkey, code: u16, flags: u64) -> bool {
        cancel.matches_key_press(code, flags)
            || (self.cancel_by_key_while_held
                && !self.toggle
                && matches!(self.state, State::Recording { .. })
                && cancel.key_code == Some(code))
    }

    /// Hold mode's cancel: Escape while the shortcut is still held, once the
    /// hold threshold made the press Hex's. Earlier, Escape may belong to a
    /// chord such as Option-Escape; a hands-free capture never takes it, as
    /// Escape there may be meant for the app in front (#786).
    fn escape_cancels_hold(&self, now: CaptureInstant) -> bool {
        !self.toggle
            && matches!(self.state, State::Recording { started_at, .. }
                if now.duration_since(started_at) >= MINIMUM_HOLD_DURATION)
    }

    /// Labs › Middle mouse dictation's cancel: Escape while this machine
    /// records hands-free, whichever input locked it.
    fn escape_cancels_locked(&self) -> bool {
        self.escape_cancels_lock && self.is_locked()
    }

    /// Whether the tap keeps Escape from the app in front at `now`: it
    /// cancels this machine's held capture, or its hands-free one while
    /// Labs › Middle mouse dictation is on.
    pub fn takes_escape(&self, now: CaptureInstant) -> bool {
        self.escape_cancels_hold(now) || self.escape_cancels_locked()
    }

    /// An Escape a recording machine saw and did nothing with, and why.
    fn log_ignored_escape(&self, now: CaptureInstant) {
        let reason = match self.state {
            State::Recording { .. } if self.toggle => "Toggle's cancel shortcut is another key",
            State::Recording { .. } => "before the hold threshold",
            State::Locked if self.toggle || self.cancel_in_any_mode => {
                "the cancel shortcut is another key"
            }
            State::Locked => "a hands-free capture in Hold mode has no cancel",
            _ => return,
        };
        let after_press_ms = match self.state {
            State::Recording { started_at, .. } => Some(signed_ms(now, started_at)),
            _ => None,
        };
        tracing::info!(
            shortcut = "dictation",
            reason,
            after_press_ms,
            "Escape ignored while recording"
        );
    }

    /// Whether a double-tap gesture is in flight and still waiting for its
    /// second tap.
    pub fn has_pending_gesture(&self) -> bool {
        self.state.is_pending_gesture()
    }

    /// Recording hands-free: locked by a double tap, a Toggle release, or
    /// `hex dictation start`.
    pub fn is_locked(&self) -> bool {
        matches!(self.state, State::Locked)
    }

    /// Recording while the trigger is physically held (`State::Recording`).
    pub fn is_holding(&self) -> bool {
        matches!(self.state, State::Recording { .. })
    }

    /// Labs › Stop phrase: ends a hands-free capture as its finishing press
    /// does. No key is down when the words finish it, so the machine goes
    /// idle as the Caps Lock finish and a suspend leave it, rather than
    /// waiting on a stale-key recovery. A held press records on, and an idle
    /// machine does nothing.
    pub fn finish_hands_free(&mut self) -> Option<HotkeyAction> {
        if !self.is_locked() {
            return None;
        }
        self.state = State::IDLE;
        self.stale_keys_neutral_since = None;
        self.chord_break_at = None;
        self.cancel_confirm.ended();
        Some(HotkeyAction::Finish)
    }

    pub fn suppresses_recognition(&self) -> bool {
        !matches!(self.state, State::Idle { .. })
    }

    pub fn set_double_tap_enabled(&mut self, enabled: bool) {
        self.double_tap_enabled = enabled;
        if !enabled {
            match &mut self.state {
                State::Idle { last_release_at } => *last_release_at = None,
                State::Recording {
                    previous_release, ..
                } => *previous_release = None,
                _ => {}
            }
        }
    }

    pub fn set_double_tap_only(&mut self, enabled: bool) {
        let allowed = self.binding.key_code.is_some() || (self.double_tap_modifiers)();
        self.double_tap_only = enabled && allowed && self.double_tap_enabled;
        // Active captures still need their release to reach the audio owner.
        if !self.double_tap_only && self.state.is_pending_gesture() {
            self.state = State::IDLE;
        }
    }

    /// Takes effect from the next press; an active capture keeps its gesture.
    pub fn set_toggle(&mut self, enabled: bool) {
        self.toggle = enabled;
    }

    /// Applies a Labs › More dictation shortcuts row's activation mode.
    /// Double-tap is enabled first because double-tap only reads it, then
    /// double-tap only, then Toggle.
    pub fn set_trigger(&mut self, mode: crate::app_settings::ExtraDictationMode) {
        let (toggle, double_tap_enabled, double_tap_only) = mode.switches();
        self.set_double_tap_enabled(double_tap_enabled);
        self.set_double_tap_only(double_tap_only);
        self.set_toggle(toggle);
    }

    /// Whether this machine takes its cancel shortcut in every trigger mode,
    /// and, while a capture is held, by its key alone with the trigger's
    /// modifiers down (Labs › Cancel in any mode).
    pub fn set_cancel_in_any_mode(&mut self, enabled: bool) {
        self.cancel_in_any_mode = enabled;
        self.cancel_by_key_while_held = enabled;
    }

    /// The cancel shortcut a held capture takes by its key alone, for the tap
    /// to keep from the app in front.
    pub fn held_cancel(&self) -> Option<RuntimeHotkey> {
        (self.cancel_by_key_while_held
            && !self.toggle
            && matches!(self.state, State::Recording { .. }))
        .then_some(self.cancel)
        .flatten()
    }

    /// Whether Escape cancels a hands-free capture in every trigger mode
    /// (Labs › Middle mouse dictation).
    pub fn set_escape_cancels_lock(&mut self, enabled: bool) {
        self.escape_cancels_lock = enabled;
    }

    /// Toggle's or an extra shortcut's cancel shortcut, or `None` for no
    /// cancel.
    pub fn set_cancel(&mut self, cancel: Option<RuntimeHotkey>) {
        self.cancel = cancel;
    }

    /// The shortcut this machine matches, for rebinding a machine by its
    /// binding.
    pub fn binding(&self) -> RuntimeHotkey {
        self.binding
    }

    pub fn set_binding(&mut self, binding: RuntimeHotkey) {
        if matches!(self.state, State::Idle { .. }) && self.binding != binding {
            self.binding = binding;
            self.state = State::IDLE;
        }
    }

    pub fn suspend(&mut self) -> Option<HotkeyAction> {
        let was_recording = self.is_recording();
        let now = CaptureInstant::now();
        self.function_modifier = (now, None);
        self.modifier_history = ModifierHistory::reset(now);
        self.state = State::IDLE;
        self.held.clear();
        self.stale_keys_neutral_since = None;
        self.chord_break_at = None;
        self.cancel_confirm.ended();
        was_recording.then_some(HotkeyAction::Cancel)
    }

    /// Locks an idle machine without a press, as a `hex dictation start`
    /// does: the next shortcut press finishes it, the same as a double-tap
    /// lock. Returns false while a press is in flight.
    pub fn lock(&mut self) -> bool {
        if !matches!(self.state, State::Idle { .. }) && !self.state.is_pending_gesture() {
            return false;
        }
        self.state = State::Locked;
        self.held.clear();
        self.stale_keys_neutral_since = None;
        self.chord_break_at = None;
        self.cancel_confirm.started(std::time::Instant::now());
        true
    }

    /// Transitions an actively held recording (`State::Recording`) into
    /// hands-free `State::Locked` so releasing the key keeps recording.
    /// Leaves `self.held` intact so the physical release is tracked normally.
    pub fn lock_active(&mut self) -> bool {
        if !matches!(self.state, State::Recording { .. }) {
            return false;
        }
        self.state = State::Locked;
        self.stale_keys_neutral_since = None;
        self.chord_break_at = None;
        self.cancel_confirm.started(std::time::Instant::now());
        true
    }

    /// A physical Caps Lock press (Labs › Caps Lock dictation). From Idle it
    /// locks a hands-free capture; from a lock it finishes it. A hold
    /// capture, a pending double tap, or another recording is left alone.
    pub fn caps_lock_toggle(&mut self) -> Option<HotkeyAction> {
        let state = match &self.state {
            State::Idle { .. } => CapsState::Idle,
            State::Locked => CapsState::Recording,
            _ => CapsState::Busy,
        };
        match press_action(state) {
            CapsAction::Start => self.lock().then_some(HotkeyAction::Start),
            CapsAction::Finish => {
                self.state = State::IDLE;
                self.held.clear();
                self.stale_keys_neutral_since = None;
                self.chord_break_at = None;
                Some(HotkeyAction::Finish)
            }
            CapsAction::Ignore => None,
        }
    }

    pub fn disarm_pending_gesture(&mut self) {
        if !self.is_recording() {
            if matches!(self.state, State::Idle { .. }) || self.state.is_pending_gesture() {
                self.state = State::IDLE;
            }
            self.stale_keys_neutral_since = None;
        }
    }

    #[cfg(test)]
    pub fn suppress_until_release(&mut self) {
        self.state = State::Dirty;
        self.stale_keys_neutral_since = None;
        self.chord_break_at = None;
    }

    // Call only after draining input. Polling repairs bookkeeping, never capture boundaries.
    pub fn recover_stale_keys(&mut self) {
        self.recover_stale_keys_with(
            CaptureInstant::now,
            // Match the annotated-session tap, including assistive keyboard input.
            || unsafe { CGEventSourceFlagsState(COMBINED_SESSION_STATE) },
            input_is_held,
        );
    }

    fn recover_stale_keys_with(
        &mut self,
        now: impl FnOnce() -> CaptureInstant,
        mut flags: impl FnMut() -> u64,
        mut key_down: impl FnMut(u16) -> bool,
    ) {
        // Arrow key metadata can leave SecondaryFn set after release. Only ignore
        // it when modifier-change events independently say Fn is not held.
        let modifiers_mask = if self.function_modifier.1 == Some(false) {
            HOTKEY_MODIFIERS_MASK & !crate::app_settings::FUNCTION_KEY_MASK
        } else {
            HOTKEY_MODIFIERS_MASK
        };
        // A missed modifier release would make the next real press of it
        // read as no change.
        let stale_modifiers = self.modifier_history.flags & modifiers_mask != 0;
        let recoverable = match self.state {
            State::Dirty => true,
            // A lock captures while the keyboard sits idle. A missed key-up would
            // otherwise block the fresh shortcut press that finishes it.
            State::Idle { .. } | State::Locked => !self.held.keys_empty() || stale_modifiers,
            _ => false,
        };
        if !recoverable {
            self.stale_keys_neutral_since = None;
            return;
        }
        // A missing modifier release can leave Dirty with no ordinary keys tracked.
        // Avoid a full scan when a tracked key is still physically held.
        let sampled_flags = flags();
        if sampled_flags & modifiers_mask != 0
            || (!self.held.keys_empty() && self.held.key_codes().all(|&code| key_down(code)))
            || (0..128).any(|code| code != POWER_KEY_CODE && key_down(code))
            // Mouse triggers share tracked keys; a stale keyboard entry must
            // not cause recovery while a tracked mouse button is still down.
            || self.held.key_codes().any(|&code| {
                crate::app_settings::HotkeyKey::mouse_button(code).is_some() && key_down(code)
            })
            || flags() & modifiers_mask != 0
        {
            self.stale_keys_neutral_since = None;
            return;
        }
        let sampled_through = now();
        let Some(neutral_since) = self.stale_keys_neutral_since else {
            self.stale_keys_neutral_since = Some(sampled_through);
            return;
        };
        if sampled_through.duration_since(neutral_since) < STALE_KEY_NEUTRAL_DURATION {
            return;
        }
        let locked = matches!(self.state, State::Locked);
        let key_codes: Vec<u16> = self.held.key_codes().copied().collect();
        // A system shortcut such as Command-Tab swallows its key's release.
        // That resync is routine when no capture records and none of the
        // stranded keys is this shortcut's own trigger: the app switcher's Tab
        // or another app's chord, left on an idle machine. A stuck trigger key
        // or modifier, and any repair while a capture records, stays a warning.
        if self.routine_recovery(locked, stale_modifiers, &key_codes) {
            tracing::debug!(
                key_count = self.held.key_count(),
                key_codes = ?key_codes,
                "resynchronized stale input tracking after neutral keyboard"
            );
        } else {
            tracing::warn!(
                key_count = self.held.key_count(),
                key_codes = ?key_codes,
                locked,
                "resynchronized stale input tracking after neutral keyboard"
            );
        }
        self.held.recover(sampled_flags);
        // The scan is not atomic, so it rebuilds the held modifiers but is no
        // neutral evidence for keys whose delayed edges may still arrive.
        self.modifier_history.flags = sampled_flags;
        self.modifier_history.flags_at = sampled_through;
        // Repair bookkeeping only: a lock keeps capturing until a fresh press.
        if !locked {
            self.state = State::IDLE;
        }
        self.chord_break_at = None;
        self.stale_keys_neutral_since = None;
        self.recovery_ignore_through = Some(sampled_through);
        self.recovery_updated_keys.clear();
    }

    /// Whether repairing the stranded keys is routine bookkeeping rather than
    /// a stuck shortcut: an idle machine, no latched modifier, and none of its
    /// own trigger key left behind.
    fn routine_recovery(&self, locked: bool, stale_modifiers: bool, key_codes: &[u16]) -> bool {
        !locked
            && !stale_modifiers
            && matches!(self.state, State::Idle { .. })
            && !key_codes
                .iter()
                .any(|&code| self.binding.key_code == Some(code))
    }

    #[cfg(test)]
    fn wait_for_release_with_state(&mut self, now: CaptureInstant, flags: u64, key_down: bool) {
        self.suspend();
        self.ignore_before = Some(now);
        if key_down && let Some(code) = self.binding.key_code {
            self.held.press(code, now);
        }
        if flags & HOTKEY_MODIFIERS_MASK != 0 || !self.held.keys_empty() {
            self.state = State::Dirty;
        }
    }

    /// Forgets the keys and modifiers this machine tracked, as when its Lab
    /// turns off. A recording in progress is left alone: the listener cancels
    /// that through its own `stop_caps_lock`.
    pub fn forget_tracked_input(&mut self) {
        self.held.clear();
        self.stale_keys_neutral_since = None;
        self.chord_break_at = None;
        self.modifier_history.flags = 0;
        self.function_modifier.1 = None;
    }

    /// The keys this machine still tracks as held, for tests that check a
    /// machine which takes no input never accumulates them.
    #[cfg(test)]
    pub fn tracked_key_codes(&self) -> Vec<u16> {
        self.held.key_codes().copied().collect()
    }
}

// The suppression tests drive the hotkey's private state, so they live under it.
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
