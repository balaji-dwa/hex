//! macOS `⌥S` shortcut for sending the visible finished annotation capsule or
//! finished dictation pill to Slippy.
//!
//! Matched in Hex's session event tap (`suppression::event_callback`) and
//! swallowed after the listener sees the key press: `ß` never leaks into the
//! frontmost app, while a held `⌥` still counts as chord evidence and never
//! starts a dictation.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::app_settings::{
    COMMAND_KEY_MASK, CONTROL_KEY_MASK, OPTION_KEY_MASK, RuntimeHotkeys, SHIFT_KEY_MASK,
};

/// ANSI `S` virtual key code fallback when the active layout has no `'s'`.
pub(super) const DEFAULT_S_KEY_CODE: u16 = 1;

/// Modifier bits relevant to `⌥S`: Option must be held without Shift, Command,
/// or Control. Caps Lock and stale SecondaryFn flags are ignored.
const MODIFIERS: u64 = SHIFT_KEY_MASK | CONTROL_KEY_MASK | OPTION_KEY_MASK | COMMAND_KEY_MASK;

/// Monotonic sequence number for whichever Slippy surface most recently started
/// offering a send.
static OFFER_SEQ: AtomicU64 = AtomicU64::new(0);

/// Fast-path mirror of `TAKEN.0 != 0` so idle keystrokes skip locking.
static TAKEN_ANY: AtomicBool = AtomicBool::new(false);
static TAKEN: Mutex<Taken> = Mutex::new(Taken(0));

/// A keyboard event as the macOS session tap reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub(crate) code: u16,
    pub(crate) down: bool,
    pub(crate) repeat: bool,
    pub(crate) flags: u64,
}

/// Which Slippy surface can take `⌥S` right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Capsule,
    DictationPill,
}

pub(super) fn next_offer_seq() -> u64 {
    OFFER_SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

/// Whether `code` with `flags` is `⌥S` (Option+S with no Shift, Command, or
/// Control) and does not match any of Hex's configured hotkeys.
pub(super) fn is_option_s(code: u16, flags: u64, s_code: u16, hotkeys: RuntimeHotkeys) -> bool {
    code == s_code
        && (flags & MODIFIERS) == OPTION_KEY_MASK
        && !hotkeys
            .all()
            .iter()
            .flatten()
            .any(|hotkey| hotkey.matches_key_press(code, flags))
}

/// Picks whichever visible surface is currently offering Slippy; if both are,
/// prefers the one that most recently started offering.
pub(super) fn select_target(active: bool, capsule_seq: u64, pill_seq: u64) -> Option<Target> {
    if !active {
        return None;
    }
    match (capsule_seq, pill_seq) {
        (0, 0) => None,
        (capsule, pill) if capsule >= pill => Some(Target::Capsule),
        _ => Some(Target::DictationPill),
    }
}

/// Tracks keys consumed by `⌥S` so repeats and releases stay swallowed without
/// leaking `ß` into the frontmost app.
#[derive(Default)]
pub(super) struct Taken(u128);

impl Taken {
    pub(super) fn decide(
        &mut self,
        key: Key,
        s_code: u16,
        hotkeys: RuntimeHotkeys,
        suspended: bool,
        target: Option<Target>,
    ) -> (bool, Option<Target>) {
        let Some(bit) = 1u128.checked_shl(u32::from(key.code)) else {
            return (false, None);
        };
        if !key.down {
            let ours = self.0 & bit != 0;
            self.0 &= !bit;
            return (ours, None);
        }
        if self.0 & bit != 0 {
            if key.repeat {
                return (true, None);
            }
            // A fresh key-down means a previous release was lost (for example
            // across a tap disable): clear the stale bit rather than swallowing
            // unrelated presses.
            self.0 &= !bit;
        }
        if suspended || key.repeat || !is_option_s(key.code, key.flags, s_code, hotkeys) {
            return (false, None);
        }
        let Some(target) = target else {
            return (false, None);
        };
        self.0 |= bit;
        (true, Some(target))
    }

    fn release(&mut self, code: u16) {
        if let Some(bit) = 1u128.checked_shl(u32::from(code)) {
            self.0 &= !bit;
        }
    }
}

/// Handles a macOS session-tap key event for Slippy's `⌥S` shortcut.
/// Returns `true` when the event must be swallowed from the frontmost app
/// (after the listener observes it).
pub(crate) fn key(key: Key) -> bool {
    let capsule_seq = super::capsule::offer_seq();
    let pill_seq = super::dictation_pill::offer_seq();
    if capsule_seq == 0 && pill_seq == 0 && !TAKEN_ANY.load(Ordering::Acquire) {
        return false;
    }
    let s_code = crate::app_settings::layout_key_code('s').unwrap_or(DEFAULT_S_KEY_CODE);
    let hotkeys = crate::app_settings::runtime_hotkeys();
    let suspended = crate::app_settings::shortcuts_suspended();
    let target = select_target(super::offered(), capsule_seq, pill_seq);
    let (swallow, fire) = {
        let mut taken = TAKEN.lock().unwrap_or_else(|error| error.into_inner());
        let decision = taken.decide(key, s_code, hotkeys, suspended, target);
        TAKEN_ANY.store(taken.0 != 0, Ordering::Release);
        decision
    };
    let Some(target) = fire else {
        return swallow;
    };
    let triggered = match target {
        Target::Capsule => super::capsule::trigger_send() || super::dictation_pill::trigger_send(),
        Target::DictationPill => {
            super::dictation_pill::trigger_send() || super::capsule::trigger_send()
        }
    };
    if !triggered {
        let mut taken = TAKEN.lock().unwrap_or_else(|error| error.into_inner());
        taken.release(key.code);
        TAKEN_ANY.store(taken.0 != 0, Ordering::Release);
        return false;
    }
    true
}
