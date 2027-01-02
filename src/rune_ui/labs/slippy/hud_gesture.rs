//! Option+Fn gestures. Only the adapter schedules timers and opens sensors.
use crate::audio::CaptureInstant;
use std::time::Duration;

pub(super) const HOLD_THRESHOLD: Duration = Duration::from_millis(280);
pub(super) const GLOBE_KEY_CODE: u16 = 179;
const ESC: u16 = 53;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HudMode {
    #[default]
    Hidden,
    Peeking,
    Interactive,
    Capture,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HudVisibility {
    #[default]
    Hidden,
    Peeking,
    Interactive,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum InkState {
    #[default]
    Off,
    Down,
    UntilShiftUp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum InputPhase {
    #[default]
    Idle,
    Pending(CaptureInstant),
    Hold,
    Unlocking,
    Walk(InkState),
}

impl InputPhase {
    pub fn shield(self) -> bool {
        // Walk draws from passive movement. The first Shift-click must
        // reach the underlying app even before the HUD redraws.
        matches!(self, Self::Hold | Self::Unlocking)
    }
    pub fn live(self) -> bool {
        matches!(self, Self::Hold | Self::Unlocking | Self::Walk(_))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SettledJob {
    #[default]
    None,
    Sealing,
    Grace,
    Paused,
    Ready,
    InFlight,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HudAction {
    ShowPeek,
    ShowInteractive,
    Hide,
    Begin(InputPhase),
    Change(InputPhase, CaptureInstant),
    Stop { at: CaptureInstant, cancel: bool },
    Revoke,
}

pub(crate) enum TapEvent {
    Flags {
        at: CaptureInstant,
        option_down: bool,
        fn_down: bool,
        shift_down: bool,
        other_mods: bool,
    },
    Key {
        at: CaptureInstant,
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

/// Option+Fn detector used when Slippy's session expired: swallows Globe
/// symmetrically so the Emoji picker stays closed, ignores chords joined long
/// after a lone Option/Fn dictation hold started, disarms on any other key or
/// modifier, and opens the Slippy sign-in pane on a clean release.
#[derive(Default)]
pub(super) struct ReauthChord {
    option_down: bool,
    fn_down: bool,
    first_down_at: Option<CaptureInstant>,
    armed: bool,
    until_release: bool,
    globe_swallowed: bool,
}

const REAUTH_CHORD_JOIN_WINDOW: Duration = Duration::from_millis(500);

impl ReauthChord {
    pub(super) fn event(&mut self, event: TapEvent) -> (TapDisposition, bool) {
        match event {
            TapEvent::Key {
                code,
                down,
                option_down,
                ..
            } => {
                if code == GLOBE_KEY_CODE {
                    let swallow = if down {
                        let swallow = self.option_down || option_down;
                        self.globe_swallowed = swallow;
                        swallow
                    } else {
                        std::mem::take(&mut self.globe_swallowed)
                    };
                    let disposition = if swallow {
                        TapDisposition::Swallow
                    } else {
                        TapDisposition::Pass
                    };
                    return (disposition, false);
                }
                self.armed = false;
                if self.option_down || self.fn_down {
                    self.until_release = true;
                }
                (TapDisposition::Pass, false)
            }
            TapEvent::Flags {
                at,
                option_down,
                fn_down,
                shift_down,
                other_mods,
            } => {
                let was_neutral = !self.option_down && !self.fn_down;
                let was_chord = self.option_down && self.fn_down;
                self.option_down = option_down;
                self.fn_down = fn_down;
                let chord = option_down && fn_down;
                let neutral = !option_down && !fn_down;
                if neutral {
                    self.first_down_at = None;
                    self.until_release = false;
                } else if was_neutral {
                    self.first_down_at = Some(at);
                }
                if shift_down || other_mods {
                    self.armed = false;
                    if !neutral {
                        self.until_release = true;
                    }
                    return (TapDisposition::Pass, false);
                }
                if !was_chord && chord && !self.until_release {
                    let fresh = self
                        .first_down_at
                        .is_none_or(|start| at.duration_since(start) <= REAUTH_CHORD_JOIN_WINDOW);
                    if fresh {
                        self.armed = true;
                    } else {
                        self.until_release = true;
                    }
                    return (TapDisposition::Pass, false);
                }
                if was_chord && !chord {
                    let open = std::mem::take(&mut self.armed);
                    self.until_release = !neutral;
                    return (TapDisposition::Pass, open);
                }
                (TapDisposition::Pass, false)
            }
        }
    }
}

/// AppKit retains the window that took each down through its up. Never
/// replay or filter either half. A press serial catches a complete click
/// between two timer ticks, even if the button is already up again.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ButtonLedger {
    pub held: u64,
    pub owned: u64,
    pub serial: u64,
}

impl ButtonLedger {
    pub fn button(&mut self, button: u32, down: bool, shield: bool) {
        let Some(bit) = 1u64.checked_shl(button) else {
            return;
        };
        if down {
            self.serial = self.serial.wrapping_add(1);
            if self.held & bit == 0 && shield {
                self.owned |= bit;
            }
            self.held |= bit;
        } else {
            self.held &= !bit;
            self.owned &= !bit;
        }
    }
}

#[derive(Default)]
pub(crate) struct HudGestureMachine {
    visibility: HudVisibility,
    pub(super) phase: InputPhase,
    pub(super) job: SettledJob,
    pub(super) buttons: ButtonLedger,
    armed_serial: u64,
    pub(super) capture_enabled: bool,
    pub(super) composer_focused: bool,
    option_down: bool,
    fn_down: bool,
    shift_down: bool,
    until_release: bool,
    owned_chord: bool,
    escape_down: bool,
}

impl HudGestureMachine {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn configure(&mut self, enabled: bool) -> bool {
        if self.capture_enabled == enabled {
            return false;
        }
        self.capture_enabled = enabled;
        let revoke = self.phase.live()
            || self.job != SettledJob::None
            || self.visibility == HudVisibility::Peeking;
        if self.phase.live() {
            self.hide();
        } else {
            self.cancel_pending();
        }
        self.owned_chord = false;
        self.job = SettledJob::None;
        revoke
    }

    pub(super) fn mode(&self) -> HudMode {
        match self.visibility {
            HudVisibility::Interactive => HudMode::Interactive,
            HudVisibility::Peeking => HudMode::Peeking,
            HudVisibility::Hidden
                if self.phase.live()
                    || !matches!(self.job, SettledJob::None | SettledJob::Ready) =>
            {
                HudMode::Capture
            }
            HudVisibility::Hidden => HudMode::Hidden,
        }
    }

    pub(super) fn chord_active(&self) -> bool {
        (self.option_down && self.fn_down)
            || self.owned_chord
            || matches!(self.phase, InputPhase::Pending(_) | InputPhase::Hold)
            || self.visibility == HudVisibility::Peeking
    }

    pub(super) fn mask_chord(&self) -> bool {
        self.owned_chord
    }

    pub(super) fn deadline(&self) -> Option<CaptureInstant> {
        match self.phase {
            InputPhase::Pending(at) if self.visibility == HudVisibility::Hidden => {
                Some(at + HOLD_THRESHOLD)
            }
            _ => None,
        }
    }

    pub(super) fn clean_arm(&self) -> bool {
        self.buttons.held == 0 && self.armed_serial == self.buttons.serial
    }

    pub(super) fn tick(&mut self, now: CaptureInstant) -> Option<HudAction> {
        if self.phase == InputPhase::Unlocking
            && !self.option_down
            && !self.fn_down
            && self.buttons.owned == 0
        {
            return self.change(InputPhase::Walk(self.resting_pen()), now);
        }
        if self.deadline().is_none_or(|deadline| now < deadline) {
            return None;
        }
        if !self.capture_enabled {
            self.phase = InputPhase::Idle;
            self.visibility = HudVisibility::Peeking;
            return Some(HudAction::ShowPeek);
        }
        if !self.clean_arm() || !matches!(self.job, SettledJob::None | SettledJob::Grace) {
            self.cancel_pending();
            if self.job == SettledJob::Ready {
                self.promote();
                return Some(HudAction::ShowInteractive);
            }
            return None;
        }
        self.job = SettledJob::None;
        self.phase = InputPhase::Hold;
        Some(HudAction::Begin(self.phase))
    }

    fn resting_pen(&self) -> InkState {
        if self.shift_down {
            InkState::UntilShiftUp
        } else {
            InkState::Off
        }
    }

    fn change(&mut self, phase: InputPhase, at: CaptureInstant) -> Option<HudAction> {
        if self.phase == phase {
            return None;
        }
        self.phase = phase;
        Some(HudAction::Change(phase, at))
    }

    pub(super) fn stop(&mut self, at: CaptureInstant, cancel: bool) -> Option<HudAction> {
        if !self.phase.live() || (!cancel && self.phase == InputPhase::Unlocking) {
            return None;
        }
        if matches!(self.phase, InputPhase::Walk(_)) {
            self.visibility = HudVisibility::Hidden;
        }
        self.settle(SettledJob::Sealing);
        Some(HudAction::Stop { at, cancel })
    }

    pub(super) fn settle(&mut self, job: SettledJob) {
        self.composer_focused = false;
        if self.phase.live() {
            self.phase = InputPhase::Idle;
            self.until_release = self.option_down || self.fn_down;
        }
        self.job = job;
    }

    pub(super) fn disarm_ink(&mut self, at: CaptureInstant) -> Option<HudAction> {
        if self.phase == InputPhase::Walk(InkState::Down) {
            self.change(InputPhase::Walk(InkState::UntilShiftUp), at)
        } else {
            None
        }
    }

    pub(super) fn event(&mut self, event: TapEvent) -> (TapDisposition, Option<HudAction>) {
        match event {
            TapEvent::Key {
                at,
                code,
                down,
                repeat,
                option_down,
                fn_down,
                shift_down,
                other_mods,
            } => {
                if code == ESC && self.escape_down {
                    self.escape_down = down;
                    return (TapDisposition::Swallow, None);
                }
                if self.phase.live() {
                    let ink = self.phase == InputPhase::Walk(InkState::Down);
                    if code == ESC && down && !repeat && (ink || self.phase == InputPhase::Hold) {
                        self.escape_down = true;
                        let action = if ink {
                            self.disarm_ink(at)
                        } else {
                            self.stop(at, true)
                        };
                        return (TapDisposition::Swallow, action);
                    }
                    if (down || option_down || fn_down || other_mods || !shift_down)
                        && let Some(action) = self.disarm_ink(at)
                    {
                        return (TapDisposition::Pass, Some(action));
                    }
                }
                if code == GLOBE_KEY_CODE {
                    return (
                        if self.option_down || option_down {
                            TapDisposition::Swallow
                        } else {
                            TapDisposition::Pass
                        },
                        None,
                    );
                }
                // SecondaryFn can be stale on arrow keys. Only flags arm the chord.
                (
                    TapDisposition::Pass,
                    if self.phase.live() {
                        None
                    } else {
                        self.cancel_pending()
                    },
                )
            }
            TapEvent::Flags {
                at,
                option_down,
                fn_down,
                shift_down,
                other_mods,
            } => {
                let was_chord = self.option_down && self.fn_down;
                let rising = !self.shift_down && shift_down;
                self.shift_down = shift_down;
                self.option_down = option_down;
                self.fn_down = fn_down;
                let chord = option_down && fn_down;
                let neutral = !option_down && !fn_down;
                if neutral {
                    self.owned_chord = false;
                    self.until_release = false;
                } else if chord && self.capture_enabled {
                    self.owned_chord = true;
                }
                let action = match self.phase {
                    InputPhase::Hold if !chord => self.stop(at, false),
                    InputPhase::Hold if rising => self.change(InputPhase::Unlocking, at),
                    InputPhase::Hold => None,
                    InputPhase::Unlocking => self.tick(at),
                    InputPhase::Walk(_) if was_chord && !chord && !self.until_release => {
                        self.hide();
                        Some(HudAction::Revoke)
                    }
                    InputPhase::Walk(ink) => {
                        let next = if !shift_down {
                            InkState::Off
                        } else if !neutral || other_mods || (rising && self.buttons.held != 0) {
                            InkState::UntilShiftUp
                        } else if rising {
                            InkState::Down
                        } else {
                            ink
                        };
                        self.change(InputPhase::Walk(next), at)
                    }
                    _ if shift_down || other_mods => self.cancel_pending(),
                    _ if was_chord && !chord => {
                        self.until_release = !neutral;
                        let pending = std::mem::take(&mut self.phase);
                        if self.visibility == HudVisibility::Peeking {
                            self.visibility = HudVisibility::Hidden;
                            Some(HudAction::Hide)
                        } else if let InputPhase::Pending(start) = pending {
                            if self.visibility == HudVisibility::Interactive {
                                self.visibility = HudVisibility::Hidden;
                                Some(HudAction::Hide)
                            } else if self.capture_enabled
                                && (at >= start + HOLD_THRESHOLD || !self.clean_arm())
                            {
                                // No presented indicator: a delayed timer cannot send.
                                None
                            } else {
                                self.visibility = HudVisibility::Interactive;
                                if self.capture_enabled
                                    && matches!(self.job, SettledJob::None | SettledJob::Grace)
                                {
                                    self.job = SettledJob::None;
                                    self.phase = InputPhase::Walk(self.resting_pen());
                                    Some(HudAction::Begin(self.phase))
                                } else {
                                    Some(HudAction::ShowInteractive)
                                }
                            }
                        } else {
                            None
                        }
                    }
                    _ if !was_chord && chord && !self.until_release => {
                        self.armed_serial = self.buttons.serial;
                        self.phase = InputPhase::Pending(at);
                        None
                    }
                    _ => None,
                };
                (TapDisposition::Pass, action)
            }
        }
    }

    pub(super) fn interrupt(&mut self) -> Option<HudAction> {
        self.option_down = false;
        self.fn_down = false;
        self.shift_down = false;
        self.escape_down = false;
        self.owned_chord = false;
        self.buttons = ButtonLedger::default();
        if self.phase.live() {
            self.settle(SettledJob::None);
            return Some(HudAction::Revoke);
        }
        self.cancel_pending()
    }

    fn cancel_pending(&mut self) -> Option<HudAction> {
        self.phase = InputPhase::Idle;
        self.until_release = self.option_down || self.fn_down;
        if self.visibility == HudVisibility::Peeking {
            self.visibility = HudVisibility::Hidden;
            return Some(HudAction::Hide);
        }
        None
    }

    /// Starts a walkthrough from the open chat's Record button, as a tap of
    /// the chord would, but without closing the chat first.
    pub(super) fn start_walkthrough(&mut self) -> Option<HudAction> {
        if !self.capture_enabled
            || self.visibility != HudVisibility::Interactive
            || self.phase.live()
            || !matches!(
                self.job,
                SettledJob::None | SettledJob::Grace | SettledJob::Ready
            )
        {
            return None;
        }
        self.composer_focused = false;
        self.job = SettledJob::None;
        self.phase = InputPhase::Walk(self.resting_pen());
        Some(HudAction::Begin(self.phase))
    }

    pub(super) fn promote(&mut self) {
        self.cancel_pending();
        self.visibility = HudVisibility::Interactive;
    }

    pub(super) fn hide(&mut self) {
        self.cancel_pending();
        self.visibility = HudVisibility::Hidden;
        self.composer_focused = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(at: CaptureInstant, option_down: bool, fn_down: bool) -> TapEvent {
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
        at: CaptureInstant,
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
        let at = CaptureInstant::now();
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
            machine.tick(chord_at + (HOLD_THRESHOLD - Duration::from_millis(1))),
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
        let at = CaptureInstant::now();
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
        let at = CaptureInstant::now();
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
        let at = CaptureInstant::now();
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
        let at = CaptureInstant::now();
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
        let at = CaptureInstant::now();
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
        let at = CaptureInstant::now();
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
        let at = CaptureInstant::now();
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
        let at = CaptureInstant::now();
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
        let at = CaptureInstant::now();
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

#[cfg(test)]
mod capture_tests {
    use super::*;
    use InkState::*;
    use InputPhase::*;
    use TapDisposition::*;
    fn t(ms: u64) -> CaptureInstant {
        CaptureInstant::ZERO + Duration::from_millis(ms)
    }
    fn flags(ms: u64, option_down: bool, fn_down: bool, shift_down: bool) -> TapEvent {
        TapEvent::Flags {
            at: t(ms),
            option_down,
            fn_down,
            shift_down,
            other_mods: false,
        }
    }
    fn key(code: u16) -> TapEvent {
        TapEvent::Key {
            at: t(320),
            code,
            down: true,
            repeat: false,
            option_down: false,
            fn_down: false,
            shift_down: true,
            other_mods: false,
        }
    }
    fn pending(first: bool) -> HudGestureMachine {
        let mut m = HudGestureMachine {
            capture_enabled: true,
            ..Default::default()
        };
        m.event(flags(0, first, !first, false));
        assert_eq!(m.event(flags(0, true, true, false)), (Pass, None));
        m
    }
    fn holding() -> HudGestureMachine {
        let mut m = pending(true);
        assert_eq!(m.tick(t(280)), Some(HudAction::Begin(Hold)));
        m
    }
    fn walking() -> HudGestureMachine {
        let mut m = pending(true);
        assert_eq!(
            m.event(flags(10, false, false, false)).1,
            Some(HudAction::Begin(Walk(Off)))
        );
        assert_eq!(m.mode(), HudMode::Interactive);
        m
    }

    #[test]
    fn tap_opens_passthrough_walk_and_second_tap_discards() {
        let mut m = walking();
        assert!(!m.phase.shield());
        m.composer_focused = true;
        assert_eq!(
            m.event(flags(20, false, false, true)).1,
            Some(HudAction::Change(Walk(Down), t(20)))
        );
        assert_eq!(m.phase, Walk(Down));
        assert_eq!(m.event(key(0)).0, Pass);
        assert_eq!(m.phase, Walk(UntilShiftUp));
        m.event(flags(330, false, false, false));
        m.event(flags(340, true, true, false));
        assert_eq!(
            m.event(flags(350, true, false, false)).1,
            Some(HudAction::Revoke)
        );
        assert_eq!(m.mode(), HudMode::Hidden);
        assert_eq!(m.phase, Idle);
    }

    #[test]
    fn both_orders_at_the_threshold_and_late_timers() {
        for first in [true, false] {
            for ms in [279, 280, 281] {
                let mut m = pending(first);
                let early = ms < 280;
                assert_eq!(m.tick(t(ms)), (!early).then_some(HudAction::Begin(Hold)));
                let release = || flags(ms, !first, first, false);
                assert_eq!(
                    m.event(release()).1,
                    Some(if early {
                        HudAction::Begin(Walk(Off))
                    } else {
                        HudAction::Stop {
                            at: t(ms),
                            cancel: false,
                        }
                    })
                );
                assert!(m.mask_chord());
                m.event(flags(300, false, false, false));
                assert!(!m.mask_chord());
                let mut late = pending(first);
                assert_eq!(
                    late.event(release()).1,
                    early.then_some(HudAction::Begin(Walk(Off)))
                );
                assert_eq!(late.tick(t(999)), None);
                assert_eq!(late.phase.live(), early);
            }
        }
    }

    #[test]
    fn cancel_and_escape_never_turn_into_a_hold_send() {
        for click in [true, false] {
            let mut m = holding();
            let action = if click {
                m.stop(t(320), true)
            } else {
                let (d, a) = m.event(key(ESC));
                assert_eq!(d, Swallow);
                a
            };
            assert_eq!(
                action,
                Some(HudAction::Stop {
                    at: t(320),
                    cancel: true
                })
            );
            assert_eq!(m.event(flags(340, false, false, false)), (Pass, None));
            assert_eq!(m.job, SettledJob::Sealing);
        }
    }

    #[test]
    fn escalation_drains_only_owned_buttons_and_needs_a_fresh_shift() {
        let mut m = holding();
        m.buttons.button(0, true, true);
        m.buttons.button(1, true, true);
        m.event(flags(300, true, true, true));
        assert_eq!(m.phase, Unlocking);
        assert_eq!(m.event(flags(320, true, false, true)).1, None);
        m.buttons.button(1, false, false);
        assert_eq!(m.event(flags(340, false, false, true)).1, None);
        assert_eq!(m.phase, Unlocking);
        m.buttons.button(0, false, false);
        m.tick(t(900));
        assert_eq!(m.phase, Walk(UntilShiftUp));
        m.event(flags(920, false, false, false));
        assert_eq!(
            m.event(flags(930, false, false, true)).1,
            Some(HudAction::Change(Walk(Down), t(930)))
        );
        assert!(!m.phase.shield());
        assert_eq!(m.phase, Walk(Down));
        assert_eq!(m.job, SettledJob::None);
    }

    #[test]
    fn escape_lifts_only_live_ink_and_return_never_sends() {
        let mut m = walking();
        for code in [ESC, 36, 0] {
            assert_eq!(m.event(key(code)), (Pass, None));
        }
        m.event(flags(50, false, false, true));
        m.tick(t(300));
        assert_eq!(m.event(key(ESC)).0, Swallow);
        assert_eq!(m.phase, Walk(UntilShiftUp));
        m.event(flags(350, false, false, false));
        m.event(flags(360, true, false, false));
        assert!(!m.mask_chord());
        assert!(!m.chord_active());
        assert_eq!(m.phase, Walk(Off));
        assert_eq!(
            m.stop(t(420), false),
            Some(HudAction::Stop {
                at: t(420),
                cancel: false
            })
        );
    }

    #[test]
    fn shift_letter_click_or_another_modifier_disarm_immediately_until_shift_up() {
        for which in 0..3 {
            let mut m = walking();
            assert_eq!(
                m.event(flags(100, false, false, true)).1,
                Some(HudAction::Change(Walk(Down), t(100)))
            );
            match which {
                0 => assert_eq!(m.event(key(0)).0, Pass),
                1 => {
                    m.buttons.button(0, true, false);
                    assert_eq!(
                        m.disarm_ink(t(110)),
                        Some(HudAction::Change(Walk(UntilShiftUp), t(110)))
                    );
                    m.buttons.button(0, false, false);
                }
                _ => {
                    m.event(flags(110, true, false, true));
                    m.event(flags(120, false, false, true));
                }
            }
            assert_eq!(m.phase, Walk(UntilShiftUp));
        }
    }

    #[test]
    fn shift_letter_and_shift_click_lift_active_ink_until_shift_up() {
        for click in [false, true] {
            let mut m = walking();
            m.event(flags(50, false, false, true));
            m.tick(t(300));
            assert_eq!(m.phase, Walk(Down));
            assert!(!m.phase.shield());
            let action = if click {
                m.buttons.button(0, true, false);
                m.disarm_ink(t(320))
            } else {
                let (disposition, action) = m.event(key(0));
                assert_eq!(disposition, Pass);
                action
            };
            assert_eq!(action, Some(HudAction::Change(Walk(UntilShiftUp), t(320))));
            m.tick(t(600));
            assert_eq!(m.phase, Walk(UntilShiftUp));
            m.event(flags(620, false, false, false));
            assert_eq!(m.phase, Walk(Off));
        }
    }

    #[test]
    fn an_app_owned_drag_stays_with_the_app_and_aborts_the_arm() {
        let mut m = pending(true);
        m.buttons.button(0, true, false);
        assert_eq!(m.tick(t(280)), None);
        m.buttons.button(1, true, true);
        m.buttons.button(0, false, true);
        assert_eq!(m.buttons.owned, 2);
        m.buttons.button(1, false, false);
        assert_eq!(m.buttons.owned, 0);
        assert_eq!(m.mode(), HudMode::Hidden);
    }

    #[test]
    fn lab_revocation_and_stopped_jobs_never_admit_another_live_take() {
        for mut machine in [holding(), walking()] {
            assert!(machine.configure(false));
            assert_eq!(machine.phase, Idle);
            assert_eq!(machine.job, SettledJob::None);
            assert_eq!(machine.mode(), HudMode::Hidden);
            assert_eq!(machine.event(flags(600, false, false, false)).1, None);
        }
        for job in [
            SettledJob::Paused,
            SettledJob::InFlight,
            SettledJob::Sealing,
            SettledJob::Failed,
            SettledJob::Ready,
        ] {
            let mut machine = pending(true);
            machine.job = job;
            machine.tick(t(280));
            assert_eq!(machine.job, job);
            assert!(!machine.phase.live());
        }
    }

    #[test]
    fn record_starts_a_walkthrough_only_from_an_idle_open_chat() {
        let mut m = HudGestureMachine {
            capture_enabled: true,
            composer_focused: true,
            ..Default::default()
        };
        assert_eq!(m.start_walkthrough(), None, "the chat must be open");
        m.promote();
        for job in [
            SettledJob::Paused,
            SettledJob::InFlight,
            SettledJob::Sealing,
        ] {
            m.job = job;
            assert_eq!(m.start_walkthrough(), None);
            assert!(!m.phase.live());
        }
        m.job = SettledJob::Grace;
        assert_eq!(m.start_walkthrough(), Some(HudAction::Begin(Walk(Off))));
        assert_eq!(m.job, SettledJob::None);
        assert!(!m.composer_focused);
        assert_eq!(m.mode(), HudMode::Interactive);
        assert_eq!(m.start_walkthrough(), None, "already recording");
        assert_eq!(walking().start_walkthrough(), None);
        let mut off = HudGestureMachine::default();
        off.promote();
        assert_eq!(off.start_walkthrough(), None, "Lab off");
        assert_eq!(off.phase, Idle);
    }

    #[test]
    fn walk_shift_starts_inking_immediately_without_hold_delay() {
        let mut m = walking();
        m.composer_focused = true;
        let (disposition, action) = m.event(flags(100, false, false, true));
        assert_eq!(disposition, Pass);
        assert_eq!(
            action,
            Some(HudAction::Change(Walk(Down), t(100))),
            "bare Shift during Walk should start inking immediately without waiting DRAW_HOLD"
        );
        assert_eq!(m.phase, Walk(Down));
        assert_eq!(m.deadline(), None);
    }
}
