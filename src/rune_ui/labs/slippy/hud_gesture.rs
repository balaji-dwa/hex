//! Option+Fn gestures. The caller supplies the clock and applies native actions.

use std::time::{Duration, Instant};

pub(super) const HOLD_THRESHOLD: Duration = Duration::from_millis(280);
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
        option_down: bool,
        fn_down: bool,
        shift_down: bool,
        other_mods: bool,
    },
    #[allow(
        dead_code,
        reason = "only the key code and option state affect an Option+Fn gesture"
    )]
    Key {
        at: Instant,
        code: u16,
        down: bool,
        repeat: bool,
        option_down: bool,
        fn_down: bool,
        shift_down: bool,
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
    Holding,
    UntilRelease,
}

pub(crate) struct HudGestureMachine {
    mode: HudMode,
    gesture: Gesture,
    option_down: bool,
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
            option_down: false,
            fn_down: false,
        }
    }

    pub(super) fn mode(&self) -> HudMode {
        self.mode
    }

    pub(super) fn chord_active(&self) -> bool {
        (self.option_down && self.fn_down)
            || matches!(self.gesture, Gesture::Pending(_) | Gesture::Holding)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match self.gesture {
            Gesture::Pending(at) if self.mode == HudMode::Hidden => Some(at + HOLD_THRESHOLD),
            _ => None,
        }
    }

    pub(super) fn tick(&mut self, now: Instant) -> Option<HudAction> {
        if self.deadline().is_none_or(|deadline| now < deadline) {
            return None;
        }
        self.gesture = Gesture::Holding;
        self.mode = HudMode::Peeking;
        Some(HudAction::ShowPeek)
    }

    pub(super) fn event(&mut self, event: TapEvent) -> (TapDisposition, Option<HudAction>) {
        match event {
            TapEvent::Key {
                code: GLOBE_KEY_CODE,
                option_down,
                ..
            } => {
                if self.option_down || option_down {
                    (TapDisposition::Swallow, None)
                } else {
                    (TapDisposition::Pass, None)
                }
            }
            // Key events can carry stale SecondaryFn metadata (e.g. Option+Arrow).
            // Only flags events arm the chord, and every non-Globe key cancels it.
            TapEvent::Key { .. } => (TapDisposition::Pass, self.cancel()),
            TapEvent::Flags {
                at,
                option_down,
                fn_down,
                shift_down,
                other_mods,
            } => {
                let was_chord = self.option_down && self.fn_down;
                self.option_down = option_down;
                self.fn_down = fn_down;
                let now_chord = option_down && fn_down;
                let action = if shift_down || other_mods {
                    self.cancel()
                } else if !option_down && !fn_down {
                    let action = if was_chord { self.release() } else { None };
                    self.gesture = Gesture::Idle;
                    action
                } else if !was_chord && now_chord {
                    self.press(at)
                } else if was_chord && !now_chord {
                    self.release()
                } else {
                    None
                };
                (TapDisposition::Pass, action)
            }
        }
    }

    fn press(&mut self, at: Instant) -> Option<HudAction> {
        if !matches!(self.gesture, Gesture::UntilRelease) {
            self.gesture = Gesture::Pending(at);
        }
        None
    }

    fn release(&mut self) -> Option<HudAction> {
        let next_idle = if self.option_down || self.fn_down {
            Gesture::UntilRelease
        } else {
            Gesture::Idle
        };
        match std::mem::replace(&mut self.gesture, next_idle) {
            Gesture::Pending(_) => {
                if self.mode == HudMode::Interactive {
                    self.mode = HudMode::Hidden;
                    Some(HudAction::Hide)
                } else {
                    self.mode = HudMode::Interactive;
                    Some(HudAction::ShowInteractive)
                }
            }
            Gesture::Holding => {
                self.mode = HudMode::Hidden;
                Some(HudAction::Hide)
            }
            _ => None,
        }
    }

    pub(super) fn interrupt(&mut self) -> Option<HudAction> {
        self.option_down = false;
        self.fn_down = false;
        self.cancel()
    }

    fn cancel(&mut self) -> Option<HudAction> {
        self.gesture = if self.option_down || self.fn_down {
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

    fn flags(at: Instant, option_down: bool, fn_down: bool) -> TapEvent {
        TapEvent::Flags {
            at,
            option_down,
            fn_down,
            shift_down: false,
            other_mods: false,
        }
    }

    fn tap_chord(
        machine: &mut HudGestureMachine,
        at: Instant,
        fn_first: bool,
    ) -> Option<HudAction> {
        if fn_first {
            assert_eq!(machine.event(flags(at, false, true)).1, None);
        } else {
            assert_eq!(machine.event(flags(at, true, false)).1, None);
        }
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(20), true, true))
                .1,
            None
        );
        let first_release = machine
            .event(flags(at + Duration::from_millis(60), !fn_first, fn_first))
            .1;
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(80), false, false))
                .1,
            None
        );
        first_release
    }

    #[test]
    fn hold_option_fn_peeks_until_either_key_is_released() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        assert_eq!(machine.event(flags(at, true, false)).1, None);
        assert_eq!(machine.deadline(), None);
        let chord_at = at + Duration::from_millis(20);
        assert_eq!(
            machine.event(flags(chord_at, true, true)),
            (TapDisposition::Pass, None)
        );
        assert!(machine.chord_active());
        assert_eq!(machine.deadline(), Some(chord_at + HOLD_THRESHOLD));
        assert_eq!(
            machine.tick(chord_at + HOLD_THRESHOLD - Duration::from_millis(1)),
            None
        );
        assert_eq!(
            machine.tick(chord_at + HOLD_THRESHOLD),
            Some(HudAction::ShowPeek)
        );
        assert_eq!(machine.mode(), HudMode::Peeking);
        assert_eq!(
            machine
                .event(flags(chord_at + Duration::from_millis(500), true, false))
                .1,
            Some(HudAction::Hide)
        );
        assert_eq!(machine.mode(), HudMode::Hidden);
        assert_eq!(
            machine
                .event(flags(chord_at + Duration::from_millis(530), false, false))
                .1,
            None
        );
    }

    #[test]
    fn single_option_fn_tap_toggles_interactive_in_either_press_order() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        assert_eq!(
            tap_chord(&mut machine, at, false),
            Some(HudAction::ShowInteractive)
        );
        assert_eq!(machine.mode(), HudMode::Interactive);
        assert_eq!(
            tap_chord(&mut machine, at + Duration::from_millis(400), true),
            Some(HudAction::Hide)
        );
        assert_eq!(machine.mode(), HudMode::Hidden);
    }

    #[test]
    fn bare_fn_or_bare_option_never_opens_hud() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        assert_eq!(machine.event(flags(at, false, true)).1, None);
        assert_eq!(machine.tick(at + Duration::from_secs(1)), None);
        assert_eq!(
            machine
                .event(flags(at + Duration::from_secs(1), false, false))
                .1,
            None
        );
        assert_eq!(
            machine
                .event(flags(at + Duration::from_secs(2), true, false))
                .1,
            None
        );
        assert_eq!(machine.tick(at + Duration::from_secs(3)), None);
        assert_eq!(
            machine
                .event(flags(at + Duration::from_secs(3), false, false))
                .1,
            None
        );
        assert_eq!(machine.mode(), HudMode::Hidden);
    }

    #[test]
    fn arrows_and_other_keys_pass_and_cancel_pending_chord() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        machine.event(flags(at, true, true));
        assert_eq!(
            machine.event(TapEvent::Key {
                at: at + Duration::from_millis(40),
                code: 123,
                down: true,
                repeat: false,
                option_down: true,
                fn_down: true,
                shift_down: false,
                other_mods: false,
            }),
            (TapDisposition::Pass, None),
        );
        assert_eq!(machine.tick(at + HOLD_THRESHOLD), None);
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(80), true, false))
                .1,
            None
        );
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(100), false, false))
                .1,
            None
        );
        assert_eq!(machine.mode(), HudMode::Hidden);
    }

    #[test]
    fn other_modifier_cancels_chord_until_release() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        machine.event(flags(at, true, true));
        assert_eq!(
            machine.event(TapEvent::Flags {
                at: at + Duration::from_millis(40),
                option_down: true,
                fn_down: true,
                shift_down: false,
                other_mods: true,
            }),
            (TapDisposition::Pass, None),
        );
        machine.event(flags(at + Duration::from_millis(80), true, true));
        assert_eq!(machine.tick(at + HOLD_THRESHOLD), None);
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(100), false, false))
                .1,
            None
        );
        assert_eq!(machine.mode(), HudMode::Hidden);
    }

    #[test]
    fn globe_key_is_swallowed_only_while_option_is_held() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        assert_eq!(
            machine.event(TapEvent::Key {
                at,
                code: GLOBE_KEY_CODE,
                down: true,
                repeat: false,
                option_down: false,
                fn_down: true,
                shift_down: false,
                other_mods: false,
            }),
            (TapDisposition::Pass, None),
        );
        machine.event(flags(at, true, true));
        for (down, repeat) in [(true, false), (true, true), (false, false)] {
            assert_eq!(
                machine.event(TapEvent::Key {
                    at,
                    code: GLOBE_KEY_CODE,
                    down,
                    repeat,
                    option_down: true,
                    fn_down: true,
                    shift_down: false,
                    other_mods: false,
                }),
                (TapDisposition::Swallow, None),
            );
        }
        assert_eq!(machine.tick(at + HOLD_THRESHOLD), Some(HudAction::ShowPeek));
    }

    #[test]
    fn interrupt_hides_peek_and_recovers_for_next_tap() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        machine.event(flags(at, true, true));
        machine.tick(at + HOLD_THRESHOLD);
        assert_eq!(machine.interrupt(), Some(HudAction::Hide));
        assert_eq!(
            tap_chord(&mut machine, at + Duration::from_millis(400), false),
            Some(HudAction::ShowInteractive)
        );
        assert_eq!(machine.interrupt(), None);
    }

    #[test]
    fn relaxed_taps_and_release_before_tick_never_drop_in_either_order() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();

        // Option first, then Fn, held 220 ms (< 280 ms HOLD_THRESHOLD): opens Interactive.
        assert_eq!(machine.event(flags(at, true, false)).1, None);
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(20), true, true))
                .1,
            None
        );
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(240), false, true))
                .1,
            Some(HudAction::ShowInteractive)
        );
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(260), false, false))
                .1,
            None
        );
        assert_eq!(machine.mode(), HudMode::Interactive);

        // Holding >= HOLD_THRESHOLD while Interactive still closes on release.
        let close_at = at + Duration::from_millis(500);
        assert_eq!(machine.event(flags(close_at, false, true)).1, None);
        assert_eq!(
            machine
                .event(flags(close_at + Duration::from_millis(20), true, true))
                .1,
            None
        );
        assert_eq!(machine.deadline(), None);
        assert_eq!(
            machine
                .event(flags(
                    close_at + HOLD_THRESHOLD + Duration::from_millis(80),
                    false,
                    false
                ))
                .1,
            Some(HudAction::Hide)
        );
        assert_eq!(machine.mode(), HudMode::Hidden);

        // Releasing right past HOLD_THRESHOLD before tick() fires Peek still opens Interactive.
        let late_at = at + Duration::from_secs(2);
        assert_eq!(machine.event(flags(late_at, true, true)).1, None);
        assert_eq!(
            machine
                .event(flags(
                    late_at + HOLD_THRESHOLD + Duration::from_millis(10),
                    false,
                    false
                ))
                .1,
            Some(HudAction::ShowInteractive)
        );
        assert_eq!(machine.mode(), HudMode::Interactive);
    }

    #[test]
    fn promoting_a_peek_consumes_the_hold_release() {
        let at = Instant::now();
        let mut machine = HudGestureMachine::default();
        machine.event(flags(at, true, true));
        machine.tick(at + HOLD_THRESHOLD);
        machine.promote();
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(230), true, false))
                .1,
            None
        );
        assert_eq!(
            machine
                .event(flags(at + Duration::from_millis(260), false, false))
                .1,
            None
        );
        assert_eq!(machine.mode(), HudMode::Interactive);
    }

    #[test]
    fn default_gesture_matches_combined_modifier_traces() {
        let at = Instant::now();
        for mask in 0..8 {
            let (shift, ctrl, cmd) = (mask & 1 != 0, mask & 2 != 0, mask & 4 != 0);
            for hold in [false, true] {
                for fn_first in [false, true] {
                    let trace = |shift_down, other_mods| {
                        let mut machine = HudGestureMachine::new();
                        let mut actions = vec![
                            machine.event(flags(at, !fn_first, fn_first)),
                            machine.event(flags(at, true, true)),
                        ];
                        if hold {
                            actions.push((TapDisposition::Pass, machine.tick(at + HOLD_THRESHOLD)));
                        }
                        for event in [
                            TapEvent::Key {
                                at,
                                code: GLOBE_KEY_CODE,
                                down: true,
                                repeat: false,
                                option_down: true,
                                fn_down: true,
                                shift_down,
                                other_mods,
                            },
                            TapEvent::Flags {
                                at,
                                option_down: true,
                                fn_down: true,
                                shift_down,
                                other_mods,
                            },
                            flags(at, fn_first, !fn_first),
                            flags(at, false, false),
                        ] {
                            actions.push(machine.event(event));
                        }
                        (
                            actions,
                            machine.mode(),
                            machine.deadline(),
                            machine.chord_active(),
                        )
                    };
                    assert_eq!(
                        trace(shift, ctrl || cmd),
                        trace(false, shift || ctrl || cmd)
                    );
                }
            }
        }
    }
}
