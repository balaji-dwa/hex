//! Pure key/modifier predicates and physical trigger query for [`super::DictationHotkey`].

use super::super::{
    CGEventSourceFlagsState, HID_SYSTEM_STATE, InputEvent, RuntimeHotkey, input_is_down,
};

/// Return and the keypad's Enter.
const RETURN_KEY_CODES: [u16; 2] = [36, 76];

pub(super) fn is_return_key(event: InputEvent) -> bool {
    matches!(
        event,
        InputEvent::Key { code, .. } | InputEvent::PhysicalKeyDown { code, .. }
            if RETURN_KEY_CODES.contains(&code)
    )
}

/// Each modifier key's device flag, left and right.
pub(super) const MODIFIER_SIDE_MASKS: [u64; 8] = {
    use crate::app_settings::{
        LEFT_COMMAND_MASK, LEFT_CONTROL_MASK, LEFT_OPTION_MASK, LEFT_SHIFT_MASK,
        RIGHT_COMMAND_MASK, RIGHT_CONTROL_MASK, RIGHT_OPTION_MASK, RIGHT_SHIFT_MASK,
    };
    [
        LEFT_CONTROL_MASK,
        RIGHT_CONTROL_MASK,
        LEFT_OPTION_MASK,
        RIGHT_OPTION_MASK,
        LEFT_SHIFT_MASK,
        RIGHT_SHIFT_MASK,
        LEFT_COMMAND_MASK,
        RIGHT_COMMAND_MASK,
    ]
};

/// The device-independent flag bits of `modifiers`, either side.
pub(super) fn modifier_mask(modifiers: crate::app_settings::HotkeyModifiers) -> u64 {
    use crate::app_settings::{
        COMMAND_KEY_MASK, CONTROL_KEY_MASK, FUNCTION_KEY_MASK, OPTION_KEY_MASK, SHIFT_KEY_MASK,
    };
    [
        (modifiers.control.is_some(), CONTROL_KEY_MASK),
        (modifiers.option.is_some(), OPTION_KEY_MASK),
        (modifiers.shift.is_some(), SHIFT_KEY_MASK),
        (modifiers.command.is_some(), COMMAND_KEY_MASK),
        (modifiers.function, FUNCTION_KEY_MASK),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(0, |mask, (_, bit)| mask | bit)
}

pub(super) fn trigger_is_physically_down(binding: RuntimeHotkey) -> bool {
    // Unit tests never read the real keyboard: a key held while they run must
    // not change their outcome, and the first HID query can deadlock in a
    // process without a window-server session.
    if cfg!(test) {
        return false;
    }
    // HID state reflects the physical keyboard. Combined-session state can
    // remain latched after synthetic events or application switching.
    // SAFETY: These are pure system queries with a documented state id.
    unsafe {
        !binding.is_empty()
            && binding.exact_modifiers(CGEventSourceFlagsState(HID_SYSTEM_STATE))
            && binding
                .key_code
                .is_none_or(|code| input_is_down(HID_SYSTEM_STATE, code))
    }
}
