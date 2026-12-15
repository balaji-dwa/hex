//! Process physical edges, track key state, and reduce shortcut gestures.
use super::*;

impl DictationHotkey {
    // Suspended shortcut matching must still observe releases of previously held keys.
    pub fn track_key_state(&mut self, event: InputEvent, at: CaptureInstant) -> Option<bool> {
        if let InputEvent::Key { code, .. } | InputEvent::PhysicalKeyDown { code, .. } = event
            && is_own_globe_key(code, self.binding)
        {
            return None;
        }
        self.stale_keys_neutral_since = None;
        let fenced = self.ignore_before.is_some_and(|changed_at| at < changed_at)
            || self
                .recovery_ignore_through
                .is_some_and(|fence| at <= fence);
        if let InputEvent::Flags(flags) = event {
            self.held.update_sides(flags, at);
        } else if matches!(event, InputEvent::TapDisabled) {
            self.held.clear_sides();
        }
        if let InputEvent::Flags(flags) = event
            && at >= self.function_modifier.0
        {
            self.function_modifier = (
                at,
                Some(flags & crate::app_settings::FUNCTION_KEY_MASK != 0),
            );
        } else if matches!(event, InputEvent::TapDisabled) {
            let now = CaptureInstant::now();
            self.function_modifier = (now, None);
            self.modifier_history = ModifierHistory::reset(now);
        }
        // Only modifier changes: key events can carry Fn as navigation metadata.
        // Fenced edges predate the evidence that replaced them.
        if let InputEvent::Flags(flags) = event
            && !fenced
            && at >= self.modifier_history.flags_at
        {
            let history = &mut self.modifier_history;
            history.flags = flags;
            history.flags_at = at;
            if flags & HOTKEY_MODIFIERS_MASK == 0 {
                history.since_neutral = 0;
                history.neutral_at = Some(at);
            } else {
                history.since_neutral |= flags & HOTKEY_MODIFIERS_MASK;
            }
        }
        if let InputEvent::Key { code, .. } = event
            && let Some(fence) = self.recovery_ignore_through
        {
            // A delayed pre-recovery release must not erase a newer press of that key.
            if at <= fence && self.recovery_updated_keys.contains(&code) {
                return None;
            }
            if at > fence {
                self.recovery_updated_keys.insert(code);
            }
        }
        Some(match event {
            InputEvent::Key { code, down, .. } => {
                if down {
                    self.held.press(code, at)
                } else {
                    self.held.release(code);
                    false
                }
            }
            InputEvent::Flags(_)
            | InputEvent::PhysicalKeyDown { .. }
            | InputEvent::MouseDown
            | InputEvent::TapDisabled => false,
        })
    }

    fn log_hid(
        &self,
        message: &'static str,
        code: u16,
        at: CaptureInstant,
        timing: HidTiming,
        press_at: CaptureInstant,
    ) {
        tracing::info!(
            shortcut = "dictation",
            cause = DiscardCause::HidKey.as_str(),
            key_code = code,
            after_press_ms = signed_ms(at, press_at),
            hid_raw = timing.raw,
            hid_clock = timing.clock.as_str(),
            hid_received_after_press_ms = signed_ms(timing.received_at, press_at),
            hid_arrival_delay_ms = signed_ms(timing.received_at, at),
            "{message}"
        );
    }

    pub fn process(&mut self, event: InputEvent, now: CaptureInstant) -> Option<HotkeyAction> {
        let was_locked = matches!(self.state, State::Locked);
        let action = self.process_event(event, now);
        self.track_chord_break(event, now, action, was_locked);
        match action {
            Some(HotkeyAction::Start) => self.cancel_confirm.started(std::time::Instant::now()),
            Some(
                HotkeyAction::Finish
                | HotkeyAction::FinishNow
                | HotkeyAction::Cancel
                | HotkeyAction::CancelShortcut
                | HotkeyAction::Discard(_),
            ) => self.cancel_confirm.ended(),
            Some(
                HotkeyAction::PasteLast
                | HotkeyAction::PlannerSteps
                | HotkeyAction::ModelSwitch
                | HotkeyAction::Meeting,
            )
            | None => {}
        }
        action
    }

    /// Whether this cancel press discards the capture now. A long capture's
    /// first press asks instead, shows the notice, and leaves the capture
    /// recording.
    fn cancel_confirmed(&mut self) -> bool {
        self.cancel_confirm
            .press_with_notice(std::time::Instant::now())
    }

    /// A bare modifier passes through to other apps, so a hold reads to them
    /// as a tap on release (Raycast's Option-tap hotkey, for one). Once Hex
    /// owns the press (a hold past the threshold, a Toggle start past the
    /// chord grace, or the press that finishes a lock) it is owed one chord
    /// breaker while still held.
    fn track_chord_break(
        &mut self,
        event: InputEvent,
        now: CaptureInstant,
        action: Option<HotkeyAction>,
        was_locked: bool,
    ) {
        if self.binding.key_code.is_some() || self.binding.modifiers.function {
            self.chord_break_at = None;
            return;
        }
        let released = match event {
            InputEvent::Flags(flags) | InputEvent::Key { flags, .. } => {
                !self.binding.required_modifiers_down(flags)
            }
            InputEvent::TapDisabled => true,
            InputEvent::PhysicalKeyDown { .. } | InputEvent::MouseDown => false,
        };
        match action {
            Some(HotkeyAction::Start) if matches!(self.state, State::Recording { .. }) => {
                // Toggle's press is usually a short tap, so it can't wait out
                // the hold; the grace lets an extra modifier pressed with it
                // discard it first.
                self.chord_break_at = Some(if self.toggle {
                    now + crate::feedback::CHORD_GRACE
                } else {
                    now + MINIMUM_HOLD_DURATION
                });
            }
            Some(HotkeyAction::Finish | HotkeyAction::FinishNow) if was_locked && !released => {
                self.chord_break_at = Some(now);
            }
            Some(_) => self.chord_break_at = None,
            None if released => self.chord_break_at = None,
            None => {}
        }
    }

    /// Whether the held press is due its chord breaker at `now`; true at most
    /// once per press.
    pub fn take_chord_break(&mut self, now: CaptureInstant) -> bool {
        let due = self.chord_break_at.is_some_and(|due_at| now >= due_at);
        if due {
            self.chord_break_at = None;
        }
        due
    }

    /// Posts the chord breaker the held press is due, if exactly its modifiers
    /// are still physically down; any other modifier already breaks the tap.
    /// The posted key carries Hex's marker, so neither shortcut machine sees
    /// it, and the key tap drops it before the focused app.
    pub fn break_chord(&mut self, now: CaptureInstant) {
        if !self.take_chord_break(now) {
            return;
        }
        // SAFETY: A read-only query of the documented HID system state.
        let flags = unsafe { CGEventSourceFlagsState(HID_SYSTEM_STATE) };
        if !self.binding.exact_modifiers(flags) {
            return;
        }
        if let Err(error) = crate::keyboard::post_chord_breaker(flags) {
            tracing::warn!(shortcut = "dictation", %error, "chord breaker failed");
        }
    }

    fn process_event(&mut self, event: InputEvent, now: CaptureInstant) -> Option<HotkeyAction> {
        self.stale_keys_neutral_since = None;
        if matches!(event, InputEvent::TapDisabled) {
            let was_recording = self.is_recording();
            let now = CaptureInstant::now();
            self.function_modifier = (now, None);
            self.modifier_history = ModifierHistory::reset(now);
            self.state = State::Dirty;
            return was_recording.then_some(HotkeyAction::Cancel);
        }
        // Queued edges from before an opt-in transition cannot start a new capture.
        if self
            .ignore_before
            .is_some_and(|changed_at| now < changed_at)
        {
            return None;
        }
        let prior = self.modifier_history;
        let fresh_key_down = self.track_key_state(event, now)?;
        let binding_press = self.binding_press(event, fresh_key_down, prior.flags);

        if self
            .recovery_ignore_through
            .is_some_and(|sampled_through| now <= sampled_through)
        {
            if binding_press {
                self.log_ignored_press("inside a stale-key recovery window");
            }
            // A key can go down during the non-atomic scan. Retain its edge but
            // require a later neutral event before accepting another gesture.
            // An old neutral release cannot invalidate the recovery's neutral sample.
            let neutral = self.reports_no_modifiers(event) && self.held.keys_empty();
            if !neutral && matches!(self.state, State::Idle { .. } | State::Dirty) {
                self.state = State::Dirty;
            }
            return None;
        }

        if fresh_key_down
            && let InputEvent::Key { code, flags, .. } = event
            && planner_press(code, flags)
        {
            if self.is_locked() {
                return None;
            }
            self.state = State::Dirty;
            return Some(HotkeyAction::PlannerSteps);
        }
        if fresh_key_down
            && let Some(action) = paste_action(event, crate::app_settings::runtime_hotkeys())
        {
            self.state = State::Dirty;
            return Some(action);
        }
        if fresh_key_down
            && let Some(action) = meeting_action(event, crate::app_settings::runtime_hotkeys())
        {
            self.state = State::Dirty;
            return Some(action);
        }
        if fresh_key_down
            && let Some(action) = model_switch_action(event, crate::app_settings::runtime_hotkeys())
        {
            // While a capture records, the tap already keeps this key from the
            // app; the press switches nothing and leaves the capture state
            // alone, so a Hold release still finishes and a Locked capture
            // still finishes on the next press.
            if self.is_recording() {
                return None;
            }
            self.state = State::Dirty;
            return Some(action);
        }
        // Toggle's cancel shortcut discards the recording, and an extra
        // shortcut takes its own in every trigger mode. The tap kept the key
        // from the app in front.
        if fresh_key_down
            && (self.toggle || self.cancel_in_any_mode)
            && self.is_recording()
            && let InputEvent::Key {
                code,
                down: true,
                flags,
            } = event
            && self
                .cancel
                .is_some_and(|cancel| self.cancel_pressed(cancel, code, flags))
        {
            if !self.cancel_confirmed() {
                return None;
            }
            self.state = State::Dirty;
            return Some(HotkeyAction::CancelShortcut);
        }
        if fresh_key_down && event.is_escape_down() {
            if let State::Recording { started_at, .. } = self.state
                && self.escape_cancels_hold(now)
            {
                if !self.cancel_confirmed() {
                    return None;
                }
                tracing::info!(
                    shortcut = "dictation",
                    after_press_ms = signed_ms(now, started_at),
                    "dictation cancelled by Escape while held"
                );
                self.state = State::Dirty;
                return Some(HotkeyAction::CancelShortcut);
            }
            if self.escape_cancels_locked() {
                if !self.cancel_confirmed() {
                    return None;
                }
                tracing::info!(
                    shortcut = "dictation",
                    "hands-free dictation cancelled by Escape"
                );
                self.state = State::Dirty;
                return Some(HotkeyAction::CancelShortcut);
            }
            self.log_ignored_escape(now);
        }

        let ignored_because = binding_press
            .then(|| self.resync_stale_press(now))
            .flatten();
        let trigger_pressed = self.trigger_pressed(event, fresh_key_down, prior.flags);
        if let InputEvent::PhysicalKeyDown { code, timing } = event
            && self.binding.key_code != Some(code)
        {
            if self.physical_key_downs.len() == PHYSICAL_KEY_DOWN_HISTORY {
                self.physical_key_downs.pop_front();
            }
            self.physical_key_downs.push_back((now, code, timing));
        }
        // HID evidence can overtake the session event of the press it follows.
        if trigger_pressed
            && matches!(
                self.state,
                State::Idle { .. } | State::AwaitingSecondTap { .. }
            )
            && let Some(&(at, code, timing)) = self.physical_key_downs.iter().find(|(at, ..)| {
                at.checked_duration_since(now)
                    .is_some_and(|after| after > Duration::ZERO && after < MINIMUM_HOLD_DURATION)
            })
        {
            self.log_hid(
                "dictation press dropped: HID key evidence overtook it",
                code,
                at,
                timing,
                now,
            );
            self.state = State::Dirty;
            return None;
        }
        let flags = match event {
            InputEvent::Flags(flags) | InputEvent::Key { flags, .. } => Some(flags),
            InputEvent::PhysicalKeyDown { .. }
            | InputEvent::MouseDown
            | InputEvent::TapDisabled => None,
        };
        let trigger_down = flags.is_some_and(|flags| {
            self.binding.required_modifiers_down(flags)
                && self
                    .binding
                    .key_code
                    .is_none_or(|code| self.held.contains_key(code))
        });
        let trigger_released = flags.is_some() && !trigger_down;
        let unrelated_key_down = matches!(
            event,
            InputEvent::Key {
                code,
                down: true,
                ..
            } | InputEvent::PhysicalKeyDown { code, .. } if self.binding.key_code != Some(code)
        );
        let extra_modifiers = flags.is_some_and(|flags| {
            self.binding.required_modifiers_down(flags) && !self.binding.exact_modifiers(flags)
        });
        // Escape is never a chord: it cancels only a held capture, above (#786).
        let chord_key_down = unrelated_key_down
            && !matches!(
                event,
                InputEvent::Key {
                    code: ESCAPE_KEY_CODE,
                    ..
                } | InputEvent::PhysicalKeyDown {
                    code: ESCAPE_KEY_CODE,
                    ..
                }
            );

        let action = match self.state {
            State::Idle { .. } if self.double_tap_only && !self.toggle && trigger_pressed => {
                self.state = State::FirstTapPressed { started_at: now };
                None
            }
            State::FirstTapPressed { started_at } if trigger_released => {
                // A lone modifier held past the hold threshold is a hold,
                // not a tap: it neither arms the double tap nor records.
                if self.binding.key_code.is_none()
                    && now.duration_since(started_at) >= MINIMUM_HOLD_DURATION
                {
                    self.state = State::IDLE;
                } else {
                    self.state = State::AwaitingSecondTap { released_at: now };
                }
                None
            }
            State::AwaitingSecondTap { released_at }
                if trigger_pressed && now.duration_since(released_at) < DOUBLE_TAP_WINDOW =>
            {
                self.state = State::SecondTapPressed {
                    first_released_at: released_at,
                };
                None
            }
            State::SecondTapPressed { first_released_at }
                if trigger_released
                    && now.duration_since(first_released_at) < DOUBLE_TAP_WINDOW =>
            {
                self.state = State::Locked;
                Some(HotkeyAction::Start)
            }
            State::SecondTapPressed { .. } if trigger_released => {
                self.state = State::IDLE;
                None
            }
            State::AwaitingSecondTap { .. }
            | State::FirstTapPressed { .. }
            | State::SecondTapPressed { .. }
                if unrelated_key_down
                    || extra_modifiers
                    || matches!(event, InputEvent::MouseDown)
                    // A modifier or side the binding doesn't cover between a
                    // keyless chord's taps is a chord too, such as Option,
                    // Command, Option. The binding's own keys may go down and
                    // up one at a time (⌃ then ⌥, or both Options).
                    || (self.binding.key_code.is_none()
                        && flags.is_some_and(|flags| {
                            flags & HOTKEY_MODIFIERS_MASK != 0
                                && !self.binding.covers_modifiers(flags)
                        })) =>
            {
                self.state = State::Dirty;
                None
            }
            State::AwaitingSecondTap { released_at }
                if now.duration_since(released_at) >= DOUBLE_TAP_WINDOW =>
            {
                self.state = if trigger_pressed {
                    State::FirstTapPressed { started_at: now }
                } else {
                    State::IDLE
                };
                None
            }
            // Toggle's stopping press, never a held key's release (Tap or
            // hold's push-to-talk finishes on release, below).
            State::Locked if trigger_pressed => {
                self.state = State::Dirty;
                Some(if self.toggle && (self.toggle_stop_immediately)() {
                    HotkeyAction::FinishNow
                } else {
                    HotkeyAction::Finish
                })
            }
            State::Idle { last_release_at } if trigger_pressed => {
                let previous_release = last_release_at.filter(|released| {
                    self.double_tap_enabled && now.duration_since(*released) < DOUBLE_TAP_WINDOW
                });
                self.state = State::Recording {
                    started_at: now,
                    previous_release,
                };
                Some(HotkeyAction::Start)
            }
            // With Labs › Tap or hold, a Toggle press held past the hold
            // threshold is push-to-talk: it falls through to finish below.
            State::Recording { started_at, .. }
                if trigger_released
                    && self.toggle
                    && (now.duration_since(started_at) < MINIMUM_HOLD_DURATION
                        || !(self.tap_or_hold)()) =>
            {
                self.state = State::Locked;
                None
            }
            State::Recording {
                previous_release: Some(released),
                ..
            } if trigger_released && now.duration_since(released) < DOUBLE_TAP_WINDOW => {
                self.state = State::Locked;
                None
            }
            State::Recording { .. } if trigger_released => {
                self.state = State::Idle {
                    last_release_at: self.double_tap_enabled.then_some(now),
                };
                Some(HotkeyAction::Finish)
            }
            State::Recording { started_at, .. }
                // Delayed HID evidence from before the press is not a chord.
                if !(matches!(event, InputEvent::PhysicalKeyDown { .. }) && now < started_at)
                    && ((now.duration_since(started_at) < MINIMUM_HOLD_DURATION
                        && (chord_key_down
                            || (matches!(event, InputEvent::MouseDown)
                                && !(crate::labs::liquid_glass_hud()
                                    && crate::rune_hud::pointer_over_hud()))
                            || extra_modifiers))
                        // A held modifier-only shortcut plus any key is a
                        // chord at any time (Spaceman's Option-1 hides its
                        // key from the session), except Return once the
                        // hold made the press Hex's: pressing it while
                        // dictating never throws the dictation away. With
                        // Labs › Hold through other keys, a key a
                        // second or more into the hold is the app's too, and
                        // the release still finishes.
                        || (chord_key_down
                            && !is_return_key(event)
                            && self.binding.key_code.is_none()
                            && !self.toggle
                            && !crate::dictation::holds_through_joining_keys(
                                (self.hold_through_keys)(),
                                self.toggle,
                                now.duration_since(started_at),
                            ))) =>
            {
                self.state = State::Dirty;
                let cause = match event {
                    InputEvent::PhysicalKeyDown { code, timing } => {
                        self.log_hid(
                            "dictation press discarded as a chord",
                            code,
                            now,
                            timing,
                            started_at,
                        );
                        DiscardCause::HidKey
                    }
                    InputEvent::Key { code, .. } if chord_key_down => {
                        tracing::info!(
                            shortcut = "dictation",
                            cause = DiscardCause::Key.as_str(),
                            key_code = code,
                            after_press_ms = signed_ms(now, started_at),
                            "dictation press discarded as a chord"
                        );
                        DiscardCause::Key
                    }
                    _ => {
                        let cause = if matches!(event, InputEvent::MouseDown) {
                            DiscardCause::Mouse
                        } else {
                            DiscardCause::ExtraModifier
                        };
                        tracing::info!(
                            shortcut = "dictation",
                            cause = cause.as_str(),
                            modifier_flags =
                                format_args!("{:#x}", flags.unwrap_or(0) & HOTKEY_MODIFIERS_MASK),
                            after_press_ms = signed_ms(now, started_at),
                            "dictation press discarded as a chord"
                        );
                        cause
                    }
                };
                Some(HotkeyAction::Discard(cause))
            }
            State::Dirty if self.reports_no_modifiers(event) && self.held.keys_empty() => {
                self.state = State::IDLE;
                None
            }
            _ => None,
        };
        if action.is_none()
            && let Some(reason) = ignored_because
        {
            self.log_ignored_press(reason);
        }
        action
    }

    /// The event reports no shortcut modifier down. macOS marks every arrow
    /// and navigation key event with SecondaryFn, so the last such key-up
    /// after a chord like Option-Down still carries it. As in
    /// `recover_stale_keys`, a key event's Fn counts only when modifier
    /// changes do not say Fn is up.
    fn reports_no_modifiers(&self, event: InputEvent) -> bool {
        match event {
            InputEvent::Flags(flags) => flags & HOTKEY_MODIFIERS_MASK == 0,
            InputEvent::Key { flags, .. } => {
                let mut mask = HOTKEY_MODIFIERS_MASK;
                if self.function_modifier.1 == Some(false) {
                    mask &= !crate::app_settings::FUNCTION_KEY_MASK;
                }
                flags & mask == 0
            }
            InputEvent::PhysicalKeyDown { .. }
            | InputEvent::MouseDown
            | InputEvent::TapDisabled => false,
        }
    }

    /// A down edge of the binding, whether or not tracked keys block it.
    fn binding_press(&self, event: InputEvent, fresh_key_down: bool, prior_flags: u64) -> bool {
        match self.binding.key_code {
            Some(_) => self.trigger_pressed(event, fresh_key_down, prior_flags),
            None => self.modifiers_went_down(event, prior_flags),
        }
    }

    /// The modifier-only binding's modifiers went down, from up, to exactly
    /// themselves. Releasing Shift off a held Shift-Option is no Option press,
    /// nor is Caps Lock or the other Option changing while Option is held.
    fn modifiers_went_down(&self, event: InputEvent, prior_flags: u64) -> bool {
        matches!(event, InputEvent::Flags(flags) if self.binding.exact_modifiers(flags))
            && !self.binding.modifiers.is_empty()
            && !self.binding.required_modifiers_down(prior_flags)
            && self.both_sides_went_down_together()
    }

    /// A system shortcut such as Command-Tab swallows its key's release, and
    /// the stale key blocks the next press until `recover_stale_keys` has
    /// sampled 100 ms of neutral keyboard. A press of the binding itself
    /// resynchronizes at once, as a fresh press, when the keyboard reported no
    /// modifiers after every tracked key went down, only the binding's
    /// modifiers went down since, and both the tracked keys and every other
    /// modifier read up now. A lock stays locked, so the press finishes it.
    /// Returns why the press stays ignored.
    fn resync_stale_press(&mut self, now: CaptureInstant) -> Option<&'static str> {
        let binding_key = self.binding.key_code;
        let stale = |code: &u16| Some(*code) != binding_key;
        let has_stale = self.held.key_codes().any(stale);
        match self.state {
            State::Dirty if has_stale => {}
            State::Dirty => return Some("waiting for a neutral keyboard"),
            // Tracked keys block only modifier-only presses outside Dirty.
            State::Idle { .. } | State::Locked if has_stale && binding_key.is_none() => {}
            _ => return None,
        }
        let history = self.modifier_history;
        // Typing after the switch is fine; only the stale keys' own presses count.
        let neutral_since_down = |code: &u16| {
            history
                .neutral_at
                .zip(self.held.key_down_at(*code))
                .is_some_and(|(neutral, down)| neutral > down)
        };
        if !self
            .held
            .key_codes()
            .filter(|code| stale(code))
            .all(neutral_since_down)
        {
            return Some("no neutral keyboard since the tracked keys went down");
        }
        let binding_mask = modifier_mask(self.binding.modifiers);
        if history.since_neutral & !binding_mask != 0 {
            return Some("another modifier went down since the keyboard was neutral");
        }
        // Key repeats refresh each key's timestamp, so a silent keyboard key is latched.
        let silent = |code: &u16| {
            crate::app_settings::HotkeyKey::mouse_button(*code).is_none()
                && self.held.key_down_at(*code).is_some_and(|down| {
                    now.checked_duration_since(down)
                        .is_some_and(|age| age >= TRACKED_KEY_REPEAT_TIMEOUT)
                })
        };
        let held: Vec<u16> = self
            .held
            .key_codes()
            .filter(|code| stale(code))
            .filter(|&&code| (self.physical.key_down)(code))
            .copied()
            .collect();
        if !held.iter().all(silent) {
            return Some("a tracked key is physically down");
        } else if !held.is_empty() {
            tracing::info!(key_codes = ?held, "tracked keys sent no key repeat; released");
        }
        // As in recovery, arrow keys can leave SecondaryFn set after release.
        let mut others = HOTKEY_MODIFIERS_MASK & !binding_mask;
        if self.function_modifier.1 == Some(false) {
            others &= !crate::app_settings::FUNCTION_KEY_MASK;
        }
        if (self.physical.flags)() & others != 0 {
            return Some("another modifier is physically down");
        }
        let key_codes: Vec<u16> = self.held.key_codes().copied().collect();
        tracing::info!(
            shortcut = "dictation",
            key_codes = ?key_codes,
            "resynchronized stale input tracking on a shortcut press"
        );
        self.held.retain_keys(|code| !stale(code));
        // Command-Tab while hands-free: the press finishes the lock.
        if !matches!(self.state, State::Locked) {
            self.state = State::IDLE;
        }
        self.stale_keys_neutral_since = None;
        // Edges stamped before the press must not finish or restart it, and a
        // delayed older release must not untrack the binding's key. Edges at
        // the press itself still count, so a same-tick chord discards it.
        self.recovery_ignore_through = now.checked_sub(Duration::from_nanos(1));
        self.recovery_updated_keys = binding_key
            .filter(|code| self.held.contains_key(*code))
            .into_iter()
            .collect();
        None
    }

    fn log_ignored_press(&self, reason: &'static str) {
        let key_codes: Vec<u16> = self.held.key_codes().copied().collect();
        tracing::info!(
            shortcut = "dictation",
            reason,
            key_codes = ?key_codes,
            "shortcut press ignored"
        );
    }

    fn trigger_pressed(&self, event: InputEvent, fresh_key_down: bool, prior_flags: u64) -> bool {
        match self.binding.key_code {
            Some(key_code) => {
                fresh_key_down
                    && matches!(
                        event,
                        InputEvent::Key {
                            code,
                            down: true,
                            flags,
                        } if code == key_code && self.binding.exact_modifiers(flags)
                    )
            }
            None => self.held.keys_empty() && self.modifiers_went_down(event, prior_flags),
        }
    }

    /// A modifier-only chord on both sides of a modifier (both Options)
    /// presses only when its two keys go down within `BOTH_SIDES_WINDOW`,
    /// in either order, as one gesture; one held and the other added later
    /// presses nothing. Other chords press as soon as their keys are down.
    fn both_sides_went_down_together(&self) -> bool {
        self.binding.both_sides_masks().all(|(left, right)| {
            match (self.held.side_down_at(left), self.held.side_down_at(right)) {
                (Some(left), Some(right)) => {
                    left.max(right).duration_since(left.min(right)) <= BOTH_SIDES_WINDOW
                }
                _ => false,
            }
        })
    }
}
