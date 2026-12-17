use super::super::hud_gesture::ButtonLedger;
use crate::capture_host::visual::{self, TimedInput};
use scrawl_capture::visual::motion::Event;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};

use super::*;

pub(crate) fn is_active() -> bool {
    slippy::active()
}

pub(crate) fn tap_event(event: TapEvent) -> TapDisposition {
    let (disposition, action, rearm, cancel_dictation) = gesture(|machine| {
        if !is_active() {
            return (TapDisposition::Pass, None, false, false);
        }
        if machine.configure(enabled()) {
            return (TapDisposition::Pass, Some(HudAction::Revoke), true, false);
        }
        let was_chord = machine.chord_active();
        let deadline = machine.deadline();
        let (disposition, action) = machine.event(event);
        let now_chord = machine.chord_active();
        (
            disposition,
            action,
            deadline != machine.deadline(),
            !was_chord && now_chord,
        )
    });
    if cancel_dictation {
        crate::recognition::cancel_shortcut_dictation();
    }
    if let Some(action) = action {
        present_gesture(action);
    }
    if rearm {
        crate::macos_rune::wake_pump();
    }
    disposition
}

pub(crate) fn interrupt() {
    BUTTONS.store(0, Release);
    COMMAND_HELD.store(false, Release);
    if let Some(action) = gesture(HudGestureMachine::interrupt) {
        present_gesture(action);
    }
    crate::macos_rune::wake_pump();
}

/// Discard everything tied to the previous account or lab session.
pub(crate) fn revoke() {
    listen(None);
    COMMAND_HELD.store(false, Release);
    INTERACTIVE_OPEN.store(false, Release);
    gesture(|machine| *machine = HudGestureMachine::default());
    hud_insets::set_watching(false);
    if let Some(overlay) = OVERLAY.get() {
        overlay.hide();
        overlay.update_if(|hud, tx| {
            let changed = hud.mode != HudMode::Hidden;
            hud.present(HudMode::Hidden, tx);
            *hud = SlippyHud {
                waker: hud.waker.take(),
                ..SlippyHud::default()
            };
            changed
        });
        crate::macos_rune::wake_pump();
    }
}

fn present_gesture(action: HudAction) {
    if let Some(overlay) = OVERLAY.get() {
        overlay.update_if(move |hud, tx| {
            if !is_active() {
                return false;
            }
            hud.apply_action(action, tx)
        });
    }
}

/// Runs on the main thread, including while the overlay has no native window.
pub(crate) fn tick() {
    let now = CaptureInstant::now();
    let (action, deadline) = if is_active() {
        gesture(|machine| {
            let on = enabled();
            let action = if machine.configure(on) {
                Some(HudAction::Revoke)
            } else {
                machine.tick(now)
            };
            (action, machine.deadline())
        })
    } else {
        (None, None)
    };
    if let Some(action) = action {
        present_gesture(action);
    }
    DEADLINE.with_borrow_mut(|timer| {
        if timer.as_ref().map(|(at, _)| *at) == deadline {
            return;
        }
        if let Some((_, old)) = timer.take() {
            old.invalidate();
        }
        if let Some(at) = deadline {
            let callback = RcBlock::new(|_: std::ptr::NonNull<NSTimer>| {
                DEADLINE.with_borrow_mut(|timer| *timer = None);
                tick();
            });
            // SAFETY: the block and timer only run on this main thread.
            let next = unsafe {
                let next = NSTimer::timerWithTimeInterval_repeats_block(
                    at.duration_since(CaptureInstant::now()).as_secs_f64(),
                    false,
                    &callback,
                );
                NSRunLoop::mainRunLoop().addTimer_forMode(&next, NSRunLoopCommonModes);
                next
            };
            *timer = Some((at, next));
        }
    });
}

pub(super) fn enabled() -> bool {
    crate::labs::slippy_visual_capture_enabled() && crate::labs::slippy_tasks_enabled()
}

pub(crate) fn shortcut_flags(flags: u64) -> u64 {
    if enabled() && gesture(|m| m.mask_chord()) {
        flags
            & !(crate::app_settings::OPTION_KEY_MASK
                | crate::app_settings::FUNCTION_KEY_MASK
                | crate::app_settings::LEFT_OPTION_MASK
                | crate::app_settings::RIGHT_OPTION_MASK)
    } else {
        flags
    }
}

static ARMED: AtomicBool = AtomicBool::new(false);
static BOUNDS: Mutex<[f32; 4]> = Mutex::new([0.; 4]);

pub(super) fn set_display(frame: [f64; 4]) {
    *BOUNDS.lock().unwrap() = frame.map(|x| x as f32);
}

pub(super) fn arm(machine: &HudGestureMachine) {
    INKING.store(machine.phase == InputPhase::Walk(InkState::Down), Release);
    ARMED.store(
        machine.capture_enabled
            && matches!(machine.phase, InputPhase::Pending(_) | InputPhase::Hold),
        Release,
    );
}

static INKING: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicBool = AtomicBool::new(false);
static SHIELD: AtomicBool = AtomicBool::new(false);
static COMMAND_HELD: AtomicBool = AtomicBool::new(false);
static INTERACTIVE_OPEN: AtomicBool = AtomicBool::new(false);
static BUTTONS: AtomicU64 = AtomicU64::new(0);
static PRESSES: AtomicU64 = AtomicU64::new(0);
static SAMPLES: Mutex<VecDeque<TimedInput>> = Mutex::new(VecDeque::new());

pub(super) fn command_held() -> bool {
    COMMAND_HELD.load(Acquire)
}

pub(super) fn set_interactive_open(open: bool) {
    INTERACTIVE_OPEN.store(open, Release);
}

pub(crate) fn observe_command_held(held: bool) {
    if COMMAND_HELD.swap(held, AcqRel) != held && INTERACTIVE_OPEN.load(Acquire) {
        if let Some(overlay) = OVERLAY.get() {
            overlay.update_if(move |hud, _| hud.set_cmd_held(held));
        }
        crate::macos_rune::wake_pump();
    }
}

pub(crate) fn close_if_open() -> bool {
    if !INTERACTIVE_OPEN.load(Acquire) {
        return false;
    }
    let Some(overlay) = OVERLAY.get() else {
        return false;
    };
    overlay.update_if(|hud, tx| {
        if hud.mode != HudMode::Interactive {
            return false;
        }
        hud.close(tx);
        true
    });
    crate::macos_rune::wake_pump();
    true
}

pub(super) fn buttons() -> ButtonLedger {
    let bits = BUTTONS.load(Acquire);
    ButtonLedger {
        held: bits & u32::MAX as u64,
        owned: bits >> 32,
        serial: PRESSES.load(Acquire),
    }
}

pub(super) fn listen(phase: Option<InputPhase>) {
    SHIELD.store(phase.is_some_and(InputPhase::shield), Release);
    LIVE.store(phase.is_some(), Release);
    if phase.is_none() {
        SAMPLES.lock().unwrap().clear();
    }
}

pub(super) fn samples(through: CaptureInstant) -> VecDeque<TimedInput> {
    visual::drain_through(&SAMPLES, through, |sample| sample.at)
}

pub(crate) fn observing_pointer(button: bool) -> bool {
    LIVE.load(Acquire) || (button && (ARMED.load(Acquire) || BUTTONS.load(Acquire) != 0))
}

/// The two session taps share one callback thread. Only that thread writes
/// the ledger. No UI lock, sensor call, or blocking queue on the motion path.
pub(crate) fn observe_pointer(
    at: CaptureInstant,
    point: [f32; 2],
    event: Event,
    button: Option<(u32, bool)>,
) {
    if let Some((button, down)) = button
        && button < 32
    {
        let mut ledger = buttons();
        let shield = SHIELD.load(Acquire)
            && BOUNDS.try_lock().is_ok_and(|bounds| {
                let [x, y, w, h] = *bounds;
                (x..x + w).contains(&point[0]) && (y..y + h).contains(&point[1])
            });
        ledger.button(button, down, shield);
        BUTTONS.store(ledger.held | (ledger.owned << 32), Release);
        PRESSES.store(ledger.serial, Release);
        if !down {
            return;
        }
        if LIVE.load(Acquire)
            && let Some(action) = gesture(|m| m.disarm_ink(at))
        {
            present_gesture(action);
        }
    }
    if LIVE.load(Acquire)
        && let Ok(mut samples) = SAMPLES.try_lock()
        && samples.len() < 256
        && LIVE.load(Acquire)
    {
        samples.push_back(TimedInput { at, point, event });
        // Drain each batch of pen input without waiting for a HUD status
        // tick or redrawing the HUD. Annotate paces the actual drawing.
        if samples.len() == 1
            && INKING.load(Acquire)
            && let Some(overlay) = OVERLAY.get()
        {
            drop(samples);
            overlay.update_if(|hud, _| {
                // A queued lift drains through its own timestamp.
                if INKING.load(Acquire)
                    && hud.capture.phase == InputPhase::Walk(InkState::Down)
                    && enabled()
                {
                    hud.capture.drain(CaptureInstant::now());
                }
                false
            });
        }
    }
}
