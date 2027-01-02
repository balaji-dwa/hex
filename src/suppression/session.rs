//! HID and annotated-session event callbacks.
use super::*;

pub(super) unsafe extern "C" fn physical_event_callback(
    _proxy: *mut c_void,
    event_type: u32,
    event: EventRef,
    user_info: *mut c_void,
) -> EventRef {
    if user_info.is_null() {
        return event;
    }
    // SAFETY: `user_info` points to the context allocated by `run_event_tap`.
    let context = unsafe { &*(user_info.cast::<EventTapContext>()) };
    if matches!(
        event_type,
        EVENT_TAP_DISABLED_BY_TIMEOUT | EVENT_TAP_DISABLED_BY_USER_INPUT
    ) {
        // Missing evidence only lets a chord count as a hold, so just resume.
        reenable_disabled_taps(context, event_type, TapKind::Physical.as_str());
        return event;
    }
    if event.is_null()
        || event_type != EVENT_KEY_DOWN
        || crate::app_settings::shortcuts_suspended()
        // SAFETY: CoreGraphics supplied a valid event to this callback.
        || unsafe { CGEventGetIntegerValueField(event, EVENT_SOURCE_USER_DATA) }
            == crate::keyboard::SYNTHETIC_EVENT_MARKER
    {
        return event;
    }
    // SAFETY: CoreGraphics supplied a valid keyboard event.
    let code = unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) as u16 };
    // SAFETY: CoreGraphics supplied a valid event.
    let flags = unsafe { CGEventGetFlags(event) };
    let flags = crate::app_settings::normalized_modifier_flags(flags, physical_keys::snapshot());
    if !is_chord_evidence(code, flags, crate::app_settings::runtime_hotkeys()) {
        return event;
    }
    // SAFETY: CoreGraphics supplied a valid event.
    let raw = unsafe { CGEventGetTimestamp(event) };
    let received_at = CaptureInstant::now();
    let (at, clock) = physical_event_instant(raw, received_at);
    send_input(
        context,
        InputEvent::PhysicalKeyDown {
            code,
            timing: HidTiming {
                raw,
                clock,
                received_at,
            },
        },
        at,
    );
    event
}

/// Whether a HID key press can reveal a chord Hex would otherwise miss.
/// Escape ends no dictation, and Hex's own shortcuts act through their session events.
pub(super) fn is_chord_evidence(code: u16, flags: u64, hotkeys: RuntimeHotkeys) -> bool {
    // The Globe key's own event is the shortcut itself for the dictation
    // shortcuts that can hold Fn: the main, second, raw, and extra ones. Any
    // other shortcut's Fn chord is still evidence of one.
    let own_globe_key = std::iter::once(hotkeys.dictation)
        .chain(hotkeys.second_dictation)
        .chain(hotkeys.raw_dictation)
        .chain(hotkeys.translate)
        .chain(hotkeys.extra_dictation.into_iter().flatten())
        .any(|binding| is_own_globe_key(code, binding));
    code != ESCAPE_KEY_CODE
        && !own_globe_key
        && !planner_press(code, flags)
        && !hotkeys
            .all()
            .iter()
            .flatten()
            .any(|hotkey| hotkey.matches_key_press(code, flags))
}

/// The Globe key's own key event, which some keyboards and remappers
/// (Karabiner-Elements) send beside the Fn modifier change. For a binding
/// that holds Fn, it is the shortcut itself, never a chord.
pub(super) fn is_own_globe_key(code: u16, binding: RuntimeHotkey) -> bool {
    code == GLOBE_KEY_CODE && binding.modifiers.function && binding.key_code != Some(code)
}

/// A flags change no key made (Mission Control's, during a trackpad
/// gesture) keeps Fn as it was: it can neither press nor release it. Only
/// the Globe key's own flags change moves Fn.
pub(super) fn keyless_function_kept(code: u16, flags: u64, function_held: bool) -> u64 {
    if code != NO_KEY_CODE {
        flags
    } else if function_held {
        flags | FUNCTION_KEY_MASK
    } else {
        flags & !FUNCTION_KEY_MASK
    }
}

/// HID-tap timestamps arrive as Mach ticks on Apple Silicon and as
/// nanoseconds on some events; keep whichever reading is recent, else `now`.
pub(super) fn physical_event_instant(raw: u64, now: CaptureInstant) -> (CaptureInstant, HidClock) {
    const RECENT: Duration = Duration::from_secs(5);
    [
        (CaptureInstant::from_mach_ticks(raw), HidClock::MachTicks),
        (CaptureInstant::from_nanos(raw), HidClock::Nanos),
    ]
    .into_iter()
    .find(|(at, _)| {
        now.checked_duration_since(*at)
            .is_some_and(|age| age <= RECENT)
    })
    .unwrap_or((now, HidClock::Arrival))
}

/// Signed milliseconds from `from` to `to`.
pub(super) fn signed_ms(to: CaptureInstant, from: CaptureInstant) -> f64 {
    (i128::from(to.as_nanos()) - i128::from(from.as_nanos())) as f64 / 1e6
}

/// kVK_ANSI_P. Use the physical key, independent of the character the
/// current input source produces for Option-Shift-P.
const PLANNER_KEY: u16 = 35;

pub(super) fn planner_binding() -> RuntimeHotkey {
    use crate::app_settings::{HotkeyModifiers, ModifierSide};
    RuntimeHotkey {
        key_code: Some(PLANNER_KEY),
        modifiers: HotkeyModifiers {
            option: Some(ModifierSide::Either),
            shift: Some(ModifierSide::Either),
            ..Default::default()
        },
    }
}

pub(super) fn planner_press(code: u16, flags: u64) -> bool {
    code == PLANNER_KEY
        && crate::rune_ui::planner::macos::enabled_now()
        && planner_binding().matches_key_press(code, flags)
}

/// Keep ownership until P comes up, even if the modifiers come up first or
/// the lab is turned off. Only the first down reaches the shortcut reducer.
fn planner_tap(context: &EventTapContext, event_type: u32, event: EventRef) -> bool {
    // SAFETY: The session callback supplied a live keyboard event.
    let code = unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) as u16 };
    if code != PLANNER_KEY {
        return false;
    }
    let down = event_type == EVENT_KEY_DOWN;
    // SAFETY: The session callback supplied a live keyboard event.
    let flags = crate::app_settings::normalized_modifier_flags(
        unsafe { CGEventGetFlags(event) },
        physical_keys::snapshot(),
    );
    if down {
        let take = !crate::app_settings::shortcuts_suspended() && planner_press(code, flags);
        // SAFETY: This is a live keyboard event. A repeat can also be the
        // first edge observed after the tap resumes.
        if unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_AUTOREPEAT) } != 0 {
            return context.planner_key_held.load(Ordering::Relaxed) || take;
        }
        context.planner_key_held.store(take, Ordering::Relaxed);
        if !take {
            return false;
        }
    } else if !context.planner_key_held.swap(false, Ordering::Relaxed) {
        return false;
    }
    // SAFETY: Annotated session event timestamps are nanoseconds.
    let at = CaptureInstant::from_nanos(unsafe { CGEventGetTimestamp(event) });
    send_input(context, InputEvent::Key { code, down, flags }, at);
    true
}

pub(super) unsafe extern "C" fn event_callback(
    _proxy: *mut c_void,
    event_type: u32,
    event: EventRef,
    user_info: *mut c_void,
) -> EventRef {
    if user_info.is_null() {
        return event;
    }
    // SAFETY: `user_info` points to the context allocated by `run_event_tap`.
    let context = unsafe { &*(user_info.cast::<EventTapContext>()) };
    if matches!(
        event_type,
        EVENT_TAP_DISABLED_BY_TIMEOUT | EVENT_TAP_DISABLED_BY_USER_INPUT
    ) {
        // The key and modifier taps share this callback.
        reenable_disabled_taps(context, event_type, "session");
        // A middle-button or screenshot release may have gone missing with the tap.
        crate::middle_mouse_dictation::reset();
        #[cfg(hex_capture)]
        crate::screenshots::reset_tap();
        crate::rune_ui::labs::slippy::hud::interrupt();
        send_input(context, InputEvent::TapDisabled, CaptureInstant::ZERO);
        return event;
    }
    if event.is_null() {
        return event;
    }
    // SAFETY: CoreGraphics supplied a valid event to this callback.
    if unsafe { CGEventGetIntegerValueField(event, EVENT_SOURCE_USER_DATA) }
        == crate::keyboard::SYNTHETIC_EVENT_MARKER
    {
        // The chord breaker has already passed the HID and session taps and
        // global monitors that watch for modifier taps; the focused app would
        // only beep at it.
        let chord_breaker = matches!(event_type, EVENT_KEY_DOWN | EVENT_KEY_UP)
            // SAFETY: CoreGraphics supplied a valid keyboard event.
            && unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) }
                == i64::from(crate::keyboard::CHORD_BREAKER_KEY_CODE);
        return if chord_breaker {
            ptr::null_mut()
        } else {
            event
        };
    }
    #[cfg(hex_capture)]
    {
        hud_effects::observe_mouse(event_type, event);
        hud_effects::observe_key_release(event_type, event);
    }
    // Labs › Middle mouse dictation: the gesture only watches the middle
    // button, whose press, drag, and release still reach the app below. A
    // middle button bound as a shortcut is that shortcut's alone.
    // A press that drags (panning, autoscroll) is the app's, never a long
    // press.
    if matches!(
        event_type,
        EVENT_OTHER_MOUSE_DOWN | EVENT_OTHER_MOUSE_UP | EVENT_OTHER_MOUSE_DRAGGED
    ) && crate::labs::middle_mouse_dictation()
        // SAFETY: CoreGraphics supplied a valid mouse event.
        && unsafe { CGEventGetIntegerValueField(event, MOUSE_EVENT_BUTTON_NUMBER) }
            == i64::from(crate::middle_mouse_dictation::MIDDLE_BUTTON)
        && !middle_button_bound(crate::app_settings::runtime_hotkeys())
    {
        // SAFETY: CoreGraphics supplied a valid mouse event.
        let CgPoint { x, y } = unsafe { CGEventGetLocation(event) };
        match event_type {
            EVENT_OTHER_MOUSE_DOWN => {
                crate::middle_mouse_dictation::press(CaptureInstant::now(), (x, y));
            }
            EVENT_OTHER_MOUSE_DRAGGED => crate::middle_mouse_dictation::drag((x, y)),
            _ => crate::middle_mouse_dictation::reset(),
        }
    }
    // Labs › Caps Lock dictation: every AlphaShift change, including Hex's
    // own lock reset, reaches the gate; no IOKit runs on this thread.
    if event_type == EVENT_FLAGS_CHANGED {
        // SAFETY: CoreGraphics supplied a valid event to this callback.
        let flags = unsafe { CGEventGetFlags(event) };
        let shift = flags & crate::caps_lock_dictation::ALPHA_SHIFT_MASK != 0;
        if crate::caps_lock_dictation::alpha_shift_changed(shift) {
            // SAFETY: CoreGraphics supplied a valid event.
            let at = CaptureInstant::from_nanos(unsafe { CGEventGetTimestamp(event) });
            crate::caps_lock_dictation::alpha_shift(shift, at);
        }
    }
    if matches!(
        event_type,
        EVENT_FLAGS_CHANGED | EVENT_KEY_DOWN | EVENT_KEY_UP
    ) && crate::rune_ui::labs::slippy::hud::is_active()
        && tap::slippy_hud_tap(
            event_type,
            event,
            context.function_held.load(Ordering::Relaxed),
        )
    {
        return ptr::null_mut();
    }
    if matches!(event_type, EVENT_KEY_DOWN | EVENT_KEY_UP)
        && planner_tap(context, event_type, event)
    {
        return ptr::null_mut();
    }
    // Swallowed keys (including Escape lifting ink) never reach the app.
    tap::slippy_pointer(event_type, event);
    #[cfg(hex_capture)]
    let screenshot_swallows = match screenshot_tap(event_type, event) {
        crate::screenshots::Take::No => false,
        crate::screenshots::Take::Only => return ptr::null_mut(),
        crate::screenshots::Take::AfterListener => true,
    };
    #[cfg(hex_capture)]
    let list_swallows = screenshot_swallows
        || match list_tap(event_type, event) {
            ListSwallow::No => false,
            ListSwallow::Only => return ptr::null_mut(),
            ListSwallow::AfterListener => true,
        };
    #[cfg(not(hex_capture))]
    let list_swallows = false;
    let list_swallows = list_swallows || slippy_tap(event_type, event);
    #[cfg(hex_capture)]
    let capture_key = if crate::capture_host::wants_input() {
        match report_capture_input(event_type, event) {
            CaptureTap::Only => return event,
            CaptureTap::Shared => None,
            CaptureTap::Key(key) => Some(key),
        }
    } else {
        None
    };
    // A press anywhere while the list or suggestions are open may fold it; the click still
    // goes to the app and to the listener as chord evidence.
    #[cfg(hex_capture)]
    if matches!(
        event_type,
        EVENT_LEFT_MOUSE_DOWN | EVENT_RIGHT_MOUSE_DOWN | EVENT_OTHER_MOUSE_DOWN
    ) && (crate::capture_host::list_open()
        || crate::capture_host::suggesting()
        || crate::capture_host::popover_open())
    {
        crate::capture_host::capsule_key(crate::capture_host::CapsuleKey::Press);
    }
    if matches!(
        event_type,
        EVENT_LEFT_MOUSE_DRAGGED | EVENT_RIGHT_MOUSE_DRAGGED | EVENT_OTHER_MOUSE_DRAGGED
    ) {
        // A swallowed press must not leak a drag into the foreground app.
        // SAFETY: CoreGraphics supplied a valid mouse event.
        let button = unsafe { CGEventGetIntegerValueField(event, MOUSE_EVENT_BUTTON_NUMBER) };
        let suppress = !crate::app_settings::shortcuts_suspended()
            && u16::try_from(button).ok().is_some_and(|button| {
                context
                    .shortcut_suppression
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .suppresses_mouse_drag(button)
            });
        return if suppress { ptr::null_mut() } else { event };
    }
    let input = match event_type {
        EVENT_FLAGS_CHANGED => {
            // SAFETY: CoreGraphics supplied a valid event to this callback.
            let (flags, code) = unsafe {
                (
                    CGEventGetFlags(event),
                    CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) as u16,
                )
            };
            let held = context.function_held.load(Ordering::Relaxed);
            let flags = keyless_function_kept(code, flags, held);
            context
                .function_held
                .store(flags & FUNCTION_KEY_MASK != 0, Ordering::Relaxed);
            let flags =
                crate::app_settings::normalized_modifier_flags(flags, physical_keys::snapshot());
            // Keep the physical flags above, but never promote a trailing
            // Option to a new bare dictation after Fn leaves first.
            InputEvent::Flags(crate::rune_ui::labs::slippy::hud::shortcut_flags(flags))
        }
        EVENT_KEY_DOWN | EVENT_KEY_UP => InputEvent::Key {
            // SAFETY: CoreGraphics supplied a valid keyboard event.
            code: unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) as u16 },
            down: event_type == EVENT_KEY_DOWN,
            // SAFETY: CoreGraphics supplied a valid event.
            flags: crate::app_settings::normalized_modifier_flags(
                unsafe { CGEventGetFlags(event) },
                physical_keys::snapshot(),
            ),
        },
        EVENT_LEFT_MOUSE_DOWN
        | EVENT_RIGHT_MOUSE_DOWN
        | EVENT_OTHER_MOUSE_DOWN
        | EVENT_LEFT_MOUSE_UP
        | EVENT_RIGHT_MOUSE_UP
        | EVENT_OTHER_MOUSE_UP => {
            // SAFETY: CoreGraphics supplied a valid mouse event.
            let button = unsafe { CGEventGetIntegerValueField(event, MOUSE_EVENT_BUTTON_NUMBER) };
            let Ok(button) = u16::try_from(button) else {
                return event;
            };
            let down = matches!(
                event_type,
                EVENT_LEFT_MOUSE_DOWN | EVENT_RIGHT_MOUSE_DOWN | EVENT_OTHER_MOUSE_DOWN
            );
            // SAFETY: CoreGraphics supplied a valid event.
            let flags = unsafe { CGEventGetFlags(event) };
            let input = mouse_input(button, down, flags, crate::app_settings::runtime_hotkeys())
                .or_else(|| {
                    // A settings change can remove the binding before release.
                    // Finish the original press's bookkeeping and suppression.
                    (!down)
                        .then(|| {
                            context
                                .shortcut_suppression
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .tracked_mouse_release(button, flags)
                        })
                        .flatten()
                });
            let Some(input) = input else {
                return event;
            };
            input
        }
        _ => return event,
    };
    // Both taps are annotated-session taps: their timestamps are nanoseconds.
    // Physical HID events used raw Mach ticks on the tested Apple Silicon system.
    // SAFETY: CoreGraphics supplied a valid event to this callback.
    let capture_at = CaptureInstant::from_nanos(unsafe { CGEventGetTimestamp(event) });
    if crate::app_settings::shortcuts_suspended() {
        #[cfg(hex_capture)]
        hud_effects::observe_key(event_type, event, true);
        context.activity.observe(input, false);
        context
            .shortcut_suppression
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .reset();
        return event;
    }
    let delivered = send_input(context, input, capture_at);
    let mut suppression = context
        .shortcut_suppression
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut hotkeys = crate::app_settings::runtime_hotkeys();
    let policy = *context
        .policy
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    hotkeys.cancel = policy.cancel();
    hotkeys.cancel_any_mode = policy.cancel_by_key();
    let suppress = suppression.process_all(input, hotkeys, delivered, policy.takes_escape());
    drop(suppression);
    context.activity.observe(input, suppress);
    // A key Hex consumed (its shortcuts, Escape) was never the app's chord.
    #[cfg(hex_capture)]
    {
        hud_effects::observe_key(event_type, event, suppress || list_swallows);
        if let Some(key) = capture_key
            && !suppress
            && !list_swallows
        {
            crate::capture_host::report_input(capture_at, key);
        }
    }
    if suppress || list_swallows {
        ptr::null_mut()
    } else {
        event
    }
}

/// What the session tap does with a key while the capture capsule's list
/// is open (`capture_host::list_open`).
#[cfg(hex_capture)]
enum ListSwallow {
    /// Not the list's.
    No,
    /// The list's Escape: kept from the app and from the listener, so it
    /// cancels nothing else.
    Only,
    /// The list's, or the release of a key it took: kept from the app, but
    /// the listener still sees it, so a held ⌥ typing a character stays a
    /// chord rather than a dictation.
    AfterListener,
}

/// Whether the capsule's list or suggestions may take a key press: only
/// while captures are on, something is open, and shortcuts are live (no
/// binding is being recorded and Hex isn't paused). With captures turned
/// off, a capsule left open takes nothing.
#[cfg(hex_capture)]
pub(super) fn list_takes_keys(capture_on: bool, open: bool, suspended: bool) -> bool {
    capture_on && open && !suspended
}

/// Hands Slippy's `⌥S` shortcut to whichever finished surface (annotation
/// capsule or dictation pill) is visible and offering Slippy right now.
/// Swallows the key from the frontmost app while letting the listener see it,
/// so holding `⌥` for `⌥S` stays a chord rather than starting a dictation.
fn slippy_tap(event_type: u32, event: EventRef) -> bool {
    if !matches!(event_type, EVENT_KEY_DOWN | EVENT_KEY_UP) {
        return false;
    }
    // SAFETY: CoreGraphics supplied a valid keyboard event.
    let (code, repeat, flags) = unsafe {
        (
            CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) as u16,
            CGEventGetIntegerValueField(event, KEYBOARD_EVENT_AUTOREPEAT) != 0,
            CGEventGetFlags(event),
        )
    };
    let flags = crate::app_settings::normalized_modifier_flags(flags, physical_keys::snapshot());
    crate::rune_ui::labs::slippy::key(crate::rune_ui::labs::slippy::Key {
        code,
        down: event_type == EVENT_KEY_DOWN,
        repeat,
        flags,
    })
}

/// Hands Labs › Screenshots its keys (`screenshots::key`): its shortcut,
/// and Escape and Space while its picker shows.
#[cfg(hex_capture)]
fn screenshot_tap(event_type: u32, event: EventRef) -> crate::screenshots::Take {
    if event_type == EVENT_FLAGS_CHANGED {
        // SAFETY: CoreGraphics supplied a valid flags-changed event.
        let flags = crate::app_settings::normalized_modifier_flags(
            unsafe { CGEventGetFlags(event) },
            physical_keys::snapshot(),
        );
        crate::screenshots::modifiers(flags);
        return crate::screenshots::Take::No;
    }
    if !matches!(event_type, EVENT_KEY_DOWN | EVENT_KEY_UP) {
        return crate::screenshots::Take::No;
    }
    // SAFETY: CoreGraphics supplied a valid keyboard event.
    let (code, repeat, raw_flags) = unsafe {
        (
            CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) as u16,
            CGEventGetIntegerValueField(event, KEYBOARD_EVENT_AUTOREPEAT) != 0,
            CGEventGetFlags(event),
        )
    };
    let flags =
        crate::app_settings::normalized_modifier_flags(raw_flags, physical_keys::snapshot());
    crate::screenshots::key(crate::screenshots::Key {
        code,
        down: event_type == EVENT_KEY_DOWN,
        repeat,
        flags,
    })
}

/// Hands the open list its keys (`capture_host::list_key`) on the tap's
/// thread; their releases stay with it even after it closes.
#[cfg(hex_capture)]
/// What a key press types in the active layout.
fn typed_text(event: EventRef) -> String {
    let mut typed = [0u16; 8];
    let mut length = 0usize;
    // SAFETY: CoreGraphics supplied a valid event, and the buffer holds
    // `typed.len()` UTF-16 units; it writes at most that many and reports
    // how many in `length`.
    unsafe { CGEventKeyboardGetUnicodeString(event, typed.len(), &mut length, typed.as_mut_ptr()) };
    String::from_utf16_lossy(&typed[..length.min(typed.len())])
}

fn list_tap(event_type: u32, event: EventRef) -> ListSwallow {
    use crate::capture_host::{CapsuleKey, ListTap, capsule_key, list_key, list_open, suggesting};
    static TAKEN: Mutex<u128> = Mutex::new(0);
    // Shift is followed always, so a release while nothing showed never
    // leaves it stuck down; the list or suggestions hear each change.
    static SHIFT: AtomicBool = AtomicBool::new(false);
    if event_type == EVENT_FLAGS_CHANGED {
        const SHIFT_MASK: u64 = 1 << 17;
        // SAFETY: CoreGraphics supplied a valid event.
        let down = unsafe { CGEventGetFlags(event) } & SHIFT_MASK != 0;
        if SHIFT.swap(down, Ordering::Relaxed) != down
            && list_takes_keys(
                crate::app_settings::capture_on(),
                list_open() || suggesting(),
                crate::app_settings::shortcuts_suspended(),
            )
        {
            capsule_key(CapsuleKey::Shift(down));
        }
        return ListSwallow::No;
    }
    if !matches!(event_type, EVENT_KEY_DOWN | EVENT_KEY_UP) {
        return ListSwallow::No;
    }
    // SAFETY: CoreGraphics supplied a valid keyboard event.
    let code = unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) } as u16;
    let Some(bit) = 1u128.checked_shl(u32::from(code)) else {
        return ListSwallow::No;
    };
    let mut taken = TAKEN.lock().unwrap_or_else(|error| error.into_inner());
    if event_type == EVENT_KEY_UP {
        let ours = *taken & bit != 0;
        *taken &= !bit;
        return if ours {
            ListSwallow::AfterListener
        } else {
            ListSwallow::No
        };
    }
    if *taken & bit != 0 {
        if !crate::paste::browse::active()
            && list_takes_keys(
                crate::app_settings::capture_on(),
                list_open(),
                crate::app_settings::shortcuts_suspended(),
            )
        {
            // SAFETY: CoreGraphics supplied a valid event.
            let flags = unsafe { CGEventGetFlags(event) };
            if let ListTap::Key(key) = list_key(code, flags, &typed_text(event))
                && key.repeats_in_search()
            {
                drop(taken);
                capsule_key(key);
            }
        }
        return ListSwallow::Only;
    }
    if crate::paste::browse::active() && !crate::app_settings::shortcuts_suspended() {
        use crate::paste::browse::{self, Key, KeyUse, Nav};
        // SAFETY: CoreGraphics supplied a valid keyboard event.
        let (flags, repeat) = unsafe {
            (
                CGEventGetFlags(event),
                CGEventGetIntegerValueField(event, KEYBOARD_EVENT_AUTOREPEAT) != 0,
            )
        };
        let bindings = crate::app_settings::runtime_hotkeys();
        let paste_last = bindings.paste_last;
        let trigger = paste_last.is_some_and(|key| key.matches_key_press(code, flags));
        let other_shortcut = !trigger
            && bindings
                .all()
                .iter()
                .flatten()
                .any(|key| key.matches_key_press(code, flags));
        let typed = typed_text(event);
        let key = Key {
            code,
            repeat,
            trigger,
            trigger_key: paste_last.is_some_and(|key| key.key_code == Some(code)),
            other_shortcut,
            copy: Key::copies(code, flags, &typed),
            typed: Key::types(flags, &typed),
        };
        match browse::key_use(key, browse::open()) {
            KeyUse::Nav(nav) if browse::nav(nav) => {
                *taken |= bit;
                return ListSwallow::Only;
            }
            KeyUse::Swallow => {
                *taken |= bit;
                return ListSwallow::Only;
            }
            KeyUse::Pass => {}
            KeyUse::Nav(_) | KeyUse::Close => {
                browse::nav(Nav::Cancel);
            }
        }
    }
    let suggesting = suggesting();
    if !list_takes_keys(
        crate::app_settings::capture_on(),
        list_open() || suggesting,
        crate::app_settings::shortcuts_suspended(),
    ) {
        return ListSwallow::No;
    }
    // SAFETY: CoreGraphics supplied a valid event.
    let flags = unsafe { CGEventGetFlags(event) };
    if crate::app_settings::runtime_hotkeys()
        .all()
        .iter()
        .flatten()
        .any(|hotkey| hotkey.matches_key_press(code, flags))
    {
        return ListSwallow::No;
    }
    let typed = typed_text(event);
    match list_key(code, flags, &typed) {
        // The suggestions take only what their keys say (the toast's Return
        // and Tab, and text once the pointer moved onto them); the rest goes
        // on (the capture shortcut reaches them through the listener).
        ListTap::Key(key) if suggesting => {
            *taken |= bit;
            drop(taken);
            if capsule_key(key) {
                ListSwallow::AfterListener
            } else {
                *TAKEN.lock().unwrap_or_else(|error| error.into_inner()) &= !bit;
                ListSwallow::No
            }
        }
        _ if suggesting => ListSwallow::No,
        ListTap::Pass => ListSwallow::No,
        ListTap::Swallow => {
            *taken |= bit;
            ListSwallow::AfterListener
        }
        ListTap::Key(key) => {
            *taken |= bit;
            drop(taken);
            let escape = key == CapsuleKey::Escape;
            capsule_key(key);
            if escape {
                ListSwallow::Only
            } else {
                ListSwallow::AfterListener
            }
        }
    }
}

/// What the session tap does with an event while a capture records.
#[cfg(hex_capture)]
enum CaptureTap {
    /// Reported; only a capture wants it, so the listener never sees it.
    Only,
    /// Reported, and it goes on to the listener too (mouse downs, modifier
    /// changes) or isn't a capture's (key ups, other buttons).
    Shared,
    /// A fresh key press: reported after suppression, only if it reaches
    /// the app, and never while a shortcut is being recorded.
    Key(crate::capture_host::Tapped),
}

/// Reports a pointer or modifier event to a recording capture
/// (`capture_host::report_input`) and says what else happens to the event.
#[cfg(hex_capture)]
fn report_capture_input(event_type: u32, event: EventRef) -> CaptureTap {
    use crate::capture_host::{Tapped, modifiers, report_input};
    use scrawl_capture::hosted_input::HostInput;
    // SAFETY: CoreGraphics supplied a valid event to this callback.
    let at = CaptureInstant::from_nanos(unsafe { CGEventGetTimestamp(event) });
    // SAFETY: CoreGraphics supplied a valid event.
    let flags = unsafe { CGEventGetFlags(event) };
    // SAFETY: CoreGraphics supplied a valid event; every event has a location.
    let CgPoint { x, y } = unsafe { CGEventGetLocation(event) };
    let held = modifiers(flags);
    let (input, capture_only) = match event_type {
        EVENT_LEFT_MOUSE_DOWN
        | EVENT_RIGHT_MOUSE_DOWN
        | EVENT_LEFT_MOUSE_UP
        | EVENT_RIGHT_MOUSE_UP => (
            Tapped::Pointer(HostInput::Button {
                down: matches!(event_type, EVENT_LEFT_MOUSE_DOWN | EVENT_RIGHT_MOUSE_DOWN),
                right: matches!(event_type, EVENT_RIGHT_MOUSE_DOWN | EVENT_RIGHT_MOUSE_UP),
                x,
                y,
                modifiers: held,
            }),
            !matches!(event_type, EVENT_LEFT_MOUSE_DOWN | EVENT_RIGHT_MOUSE_DOWN),
        ),
        EVENT_MOUSE_MOVED
        | EVENT_LEFT_MOUSE_DRAGGED
        | EVENT_RIGHT_MOUSE_DRAGGED
        | EVENT_OTHER_MOUSE_DRAGGED => (
            Tapped::Pointer(HostInput::Moved {
                x,
                y,
                modifiers: held,
            }),
            true,
        ),
        EVENT_SCROLL_WHEEL => (
            Tapped::Pointer(HostInput::Scroll {
                x,
                y,
                // SAFETY: CoreGraphics supplied a valid scroll event.
                dx: unsafe { CGEventGetIntegerValueField(event, SCROLL_WHEEL_DELTA_AXIS_2) } as f64,
                // SAFETY: CoreGraphics supplied a valid scroll event.
                dy: unsafe { CGEventGetIntegerValueField(event, SCROLL_WHEEL_DELTA_AXIS_1) } as f64,
            }),
            true,
        ),
        EVENT_FLAGS_CHANGED => (
            Tapped::Pointer(HostInput::ModifiersChanged {
                x,
                y,
                modifiers: held,
            }),
            false,
        ),
        // SAFETY: CoreGraphics supplied a valid keyboard event.
        EVENT_KEY_DOWN
            if unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_AUTOREPEAT) } == 0 =>
        {
            return CaptureTap::Key(Tapped::Key {
                // SAFETY: CoreGraphics supplied a valid keyboard event.
                code: unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) as u16 },
                flags,
            });
        }
        EVENT_OTHER_MOUSE_DOWN | EVENT_KEY_DOWN | EVENT_KEY_UP => return CaptureTap::Shared,
        _ => return CaptureTap::Only,
    };
    report_input(at, input);
    if capture_only {
        CaptureTap::Only
    } else {
        CaptureTap::Shared
    }
}
