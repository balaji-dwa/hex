//! Fn-only gestures. The caller supplies the clock and applies native actions.

use std::time::{Duration, Instant};

pub(super) const HOLD_THRESHOLD: Duration = Duration::from_millis(180);
pub(super) const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(320);
pub(super) const GLOBE_KEY_CODE: u16 = 179;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HudMode {
    #[default]
    Hidden,
    Peeking,
    Interactive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HudAction {
    ShowPeek,
    ShowInteractive,
    Hide,
}

pub(crate) enum TapEvent {
    Flags {
        at: Instant,
        fn_down: bool,
        other_mods: bool,
    },
    #[allow(dead_code, reason = "only the key code affects an Fn gesture")]
    Key {
        at: Instant,
        code: u16,
        down: bool,
        repeat: bool,
        fn_down: bool,
        other_mods: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TapDisposition {
    Pass,
    Swallow,
}

#[derive(Default)]
enum Gesture {
    #[default]
    Idle,
    Pending(Instant),
    PendingDoubleTap(Instant),
    Holding,
    UntilRelease,
}

pub(crate) struct HudGestureMachine {
    mode: HudMode,
    gesture: Gesture,
    fn_down: bool,
}

impl Default for HudGestureMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl HudGestureMachine {
    pub(super) const fn new() -> Self {
        Self {
            mode: HudMode::Hidden,
            gesture: Gesture::Idle,
            fn_down: false,
        }
    }

    pub(super) fn mode(&self) -> HudMode {
        self.mode
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match self.gesture {
            Gesture::Pending(at) if self.mode == HudMode::Hidden => Some(at + HOLD_THRESHOLD),
            Gesture::PendingDoubleTap(until) => Some(until),
            _ => None,
        }
    }

    pub(super) fn tick(&mut self, now: Instant) -> Option<HudAction> {
        if self.deadline().is_none_or(|deadline| now < deadline) {
            return None;
        }
        if matches!(self.gesture, Gesture::Pending(_)) {
            self.gesture = Gesture::Holding;
            self.mode = HudMode::Peeking;
            Some(HudAction::ShowPeek)
        } else {
            self.gesture = Gesture::Idle;
            None
        }
    }

    pub(super) fn event(&mut self, event: TapEvent) -> (TapDisposition, Option<HudAction>) {
        match event {
            TapEvent::Key {
                code: GLOBE_KEY_CODE,
                ..
            } => (TapDisposition::Swallow, None),
            // Key events can carry stale SecondaryFn metadata. Only flags
            // events establish a new press, and every other key breaks it.
            TapEvent::Key { .. } => (TapDisposition::Pass, self.cancel()),
            TapEvent::Flags {
                at,
                fn_down,
                other_mods,
            } => {
                let changed = self.fn_down != fn_down;
                self.fn_down = fn_down;
                let action = if other_mods {
                    self.cancel()
                } else if changed && fn_down {
                    self.press(at)
                } else if changed {
                    self.release(at)
                } else {
                    None
                };
                (TapDisposition::Pass, action)
            }
        }
    }

    fn press(&mut self, at: Instant) -> Option<HudAction> {
        if matches!(self.gesture, Gesture::PendingDoubleTap(until) if at < until) {
            self.gesture = Gesture::UntilRelease;
            if self.mode == HudMode::Interactive {
                self.mode = HudMode::Hidden;
                return Some(HudAction::Hide);
            }
            self.mode = HudMode::Interactive;
            return Some(HudAction::ShowInteractive);
        }
        if !matches!(self.gesture, Gesture::UntilRelease) {
            self.gesture = Gesture::Pending(at);
        }
        None
    }

    fn release(&mut self, at: Instant) -> Option<HudAction> {
        match std::mem::take(&mut self.gesture) {
            Gesture::Pending(pressed) if at.duration_since(pressed) < HOLD_THRESHOLD => {
                self.gesture = Gesture::PendingDoubleTap(at + DOUBLE_TAP_WINDOW);
                None
            }
            Gesture::Holding => {
                self.mode = HudMode::Hidden;
                Some(HudAction::Hide)
            }
            _ => None,
        }
    }

    pub(super) fn interrupt(&mut self) -> Option<HudAction> {
        self.fn_down = false;
        self.cancel()
    }

    fn cancel(&mut self) -> Option<HudAction> {
        self.gesture = if self.fn_down {
            Gesture::UntilRelease
        } else {
            Gesture::Idle
        };
        if self.mode == HudMode::Peeking {
            self.mode = HudMode::Hidden;
            return Some(HudAction::Hide);
        }
        None
    }

    pub(super) fn promote(&mut self) {
        self.cancel();
        self.mode = HudMode::Interactive;
    }

    pub(super) fn hide(&mut self) {
        self.cancel();
        self.mode = HudMode::Hidden;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(at: Instant, fn_down: bool) -> TapEvent {
        TapEvent::Flags {
            at,
            fn_down,
            other_mods: false,
        }
    }

    fn tap(machine: &mut HudGestureMachine, at: Instant) -> Option<HudAction> {
        let (_, action) = machine.event(flags(at, true));
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(40), false))
                .1,
            None
        );
        action
    }

    #[test]
    fn hold_peeks_until_fn_is_released() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        assert_eq!(machine.event(flags(at, true)), (TapDisposition::Pass, None));
        assert_eq!(machine.deadline(), Some(at + HOLD_THRESHOLD));
        assert_eq!(
            machine.tick(at + HOLD_THRESHOLD - Duration::from_millis(1)),
            None
        );
        assert_eq!(machine.tick(at + HOLD_THRESHOLD), Some(HudAction::ShowPeek));
        assert_eq!(machine.mode(), HudMode::Peeking);
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(500), false))
                .1,
            Some(HudAction::Hide)
        );
    }

    #[test]
    fn double_tap_opens_and_a_second_double_tap_closes() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        assert_eq!(tap(&mut machine, at), None);
        let second = at + Duration::from_millis(200);
        assert_eq!(
            machine.event(flags(second, true)).1,
            Some(HudAction::ShowInteractive)
        );
        assert_eq!(machine.mode(), HudMode::Interactive);
        assert_eq!(machine.tick(second + HOLD_THRESHOLD), None);
        assert_eq!(
            machine
                .event(flags(second + Duration::from_millis(240), false))
                .1,
            None
        );
        let later = second + Duration::from_secs(1);
        assert_eq!(tap(&mut machine, later), None);
        assert_eq!(
            tap(&mut machine, later + Duration::from_millis(200)),
            Some(HudAction::Hide)
        );
        assert_eq!(machine.mode(), HudMode::Hidden);
    }

    #[test]
    fn lone_tap_expires_without_opening() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        tap(&mut machine, at);
        let deadline = machine.deadline().unwrap();
        assert_eq!(machine.tick(deadline), None);
        assert_eq!(machine.deadline(), None);
        assert_eq!(machine.mode(), HudMode::Hidden);
    }

    #[test]
    fn arrows_and_function_keys_pass_and_cancel_both_pending_gestures() {
        for (code, after_tap) in [(123, false), (122, true)] {
            let at = Instant::now();
            let mut machine = HudGestureMachine::default();
            if after_tap {
                tap(&mut machine, at);
            } else {
                machine.event(flags(at, true));
            }
            assert_eq!(
                machine.event(TapEvent::Key {
                    at: at + Duration::from_millis(80),
                    code,
                    down: true,
                    repeat: false,
                    fn_down: !after_tap,
                    other_mods: false,
                }),
                (TapDisposition::Pass, None),
            );
            assert_eq!(
                machine
                    .event(flags(at + Duration::from_millis(100), false))
                    .1,
                None
            );
            assert_eq!(machine.tick(at + HOLD_THRESHOLD), None);
            assert_eq!(tap(&mut machine, at + Duration::from_millis(200)), None);
        }
    }

    #[test]
    fn other_modifier_cancels_without_arming_on_its_release() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        machine.event(flags(at, true));
        assert_eq!(
            machine.event(TapEvent::Flags {
                at: at + Duration::from_millis(40),
                fn_down: true,
                other_mods: true,
            }),
            (TapDisposition::Pass, None),
        );
        machine.event(flags(at + Duration::from_millis(80), true));
        assert_eq!(machine.tick(at + HOLD_THRESHOLD), None);
        assert_eq!(machine.event(flags(at + HOLD_THRESHOLD, false)).1, None);
        assert_eq!(machine.deadline(), None);
    }

    #[test]
    fn globe_press_repeat_and_release_are_swallowed() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        machine.event(flags(at, true));
        for (down, repeat) in [(true, false), (true, true), (false, false)] {
            assert_eq!(
                machine.event(TapEvent::Key {
                    at,
                    code: GLOBE_KEY_CODE,
                    down,
                    repeat,
                    fn_down: true,
                    other_mods: true,
                }),
                (TapDisposition::Swallow, None),
            );
        }
        assert_eq!(machine.tick(at + HOLD_THRESHOLD), Some(HudAction::ShowPeek));
    }

    #[test]
    fn interrupt_hides_peek_and_waits_for_a_fresh_press() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        machine.event(flags(at, true));
        machine.tick(at + HOLD_THRESHOLD);
        assert_eq!(machine.interrupt(), Some(HudAction::Hide));
        machine.event(flags(at + Duration::from_millis(200), false));
        assert_eq!(tap(&mut machine, at + Duration::from_millis(240)), None);
        assert_eq!(
            tap(&mut machine, at + Duration::from_millis(360)),
            Some(HudAction::ShowInteractive)
        );
        assert_eq!(machine.interrupt(), None);
    }

    #[test]
    fn interrupt_recovers_when_the_release_was_lost() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::new();
        machine.event(flags(at, true));
        machine.interrupt();
        assert_eq!(tap(&mut machine, at + Duration::from_millis(500)), None);
        assert_eq!(
            tap(&mut machine, at + Duration::from_millis(700)),
            Some(HudAction::ShowInteractive)
        );
    }

    #[test]
    fn promoting_a_peek_consumes_the_hold_release() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        machine.event(flags(at, true));
        machine.tick(at + HOLD_THRESHOLD);
        machine.promote();
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(230), false))
                .1,
            None
        );
        assert_eq!(machine.mode(), HudMode::Interactive);
    }
}
