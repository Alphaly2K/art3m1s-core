// SPDX-License-Identifier: MPL-2.0

use std::collections::BTreeSet;

use art3m1s_cmvs::cmvs_core::host::input::{ActionInput, KeyBindings};
use art3m1s_cmvs::cmvs_host::InputState;

#[derive(Default)]
pub(crate) struct HostInput {
    // Store physical/virtual codes so shared modifiers (e.g. L/R Shift or Ctrl)
    // remain held until every physical key mapped to the same CMVS code releases.
    keys: BTreeSet<i32>,
    buttons: BTreeSet<i32>,
    wheel: f32,
    clear_pending: bool,
}

impl HostInput {
    pub fn apply(
        &mut self,
        state: &mut InputState,
        kind: u32,
        x: f32,
        y: f32,
        code: i32,
        value: f32,
    ) -> Result<(), String> {
        if !(x.is_finite() && y.is_finite() && value.is_finite()) {
            return Err("input values must be finite".into());
        }
        match kind {
            1 => {
                state.set_pointer(x.round() as i32, y.round() as i32);
            }
            2 | 3 => {
                state.set_pointer(x.round() as i32, y.round() as i32);
                let Some(cmvs_code) = mouse_code(code) else {
                    return Ok(());
                };
                if kind == 2 {
                    let already_held = self
                        .buttons
                        .iter()
                        .filter_map(|&b| mouse_code(b))
                        .any(|c| c == cmvs_code);
                    if self.buttons.insert(code) && !already_held {
                        let _ = state.pulse(usize::from(cmvs_code));
                    }
                } else {
                    self.buttons.remove(&code);
                }
            }
            4 | 5 => {
                let Some(cmvs_code) = vk_to_cmvs(code) else {
                    return Ok(());
                };
                if kind == 4 {
                    let already_held = self
                        .keys
                        .iter()
                        .filter_map(|&k| vk_to_cmvs(k))
                        .any(|c| c == cmvs_code);
                    if self.keys.insert(code) && !already_held {
                        let _ = state.pulse(usize::from(cmvs_code));
                    }
                } else {
                    self.keys.remove(&code);
                }
            }
            6 => {
                state.set_pointer(x.round() as i32, y.round() as i32);
                self.wheel += value;
            }
            7 => self.cancel(state),
            other => return Err(format!("unsupported input kind {other}")),
        }
        Ok(())
    }

    pub fn cancel(&mut self, state: &mut InputState) {
        self.keys.clear();
        self.buttons.clear();
        self.wheel = 0.0;
        self.clear_pending = true;
        state.clear_held();
    }

    pub fn sample(
        &mut self,
        state: &mut InputState,
        bindings: &KeyBindings,
        action_input: &mut ActionInput,
    ) {
        if std::mem::take(&mut self.clear_pending) {
            state.clear(action_input);
        }
        state.clear_held();
        for &vk in &self.keys {
            if let Some(code) = vk_to_cmvs(vk) {
                let _ = state.set_held(usize::from(code), true);
            }
        }
        for &button in &self.buttons {
            if let Some(code) = mouse_code(button) {
                let _ = state.set_held(usize::from(code), true);
            }
        }
        if self.wheel > 0.0 {
            let _ = state.pulse(4);
        } else if self.wheel < 0.0 {
            let _ = state.pulse(5);
        }
        self.wheel = 0.0;
        state.sample(bindings, action_input);
    }
}

pub(crate) fn mouse_code(code: i32) -> Option<u8> {
    match code {
        1 => Some(1), // Left
        2 => Some(3), // Right
        3 => Some(2), // Middle
        4 => Some(6), // Back
        5 => Some(7), // Forward
        _ => None,
    }
}

pub(crate) fn vk_to_cmvs(vk: i32) -> Option<u8> {
    let code = match vk {
        0x08 => 20,               // Backspace
        0x09 => 21,               // Tab
        0x0D => 22,               // Enter
        0x10 | 0xA0 | 0xA1 => 23, // Shift
        0x11 | 0xA2 | 0xA3 => 24, // Control
        0x1B => 25,               // Escape
        0x20 => 26,               // Space
        0x21 => 27,               // PageUp
        0x22 => 28,               // PageDown
        0x23 => 29,               // End
        0x24 => 30,               // Home
        0x2D => 31,               // Insert
        0x2E => 32,               // Delete
        0x26 => 33,               // Up
        0x28 => 34,               // Down
        0x25 => 35,               // Left
        0x27 => 36,               // Right
        0x60..=0x69 => 37 + (vk - 0x60) as u8,
        0x6A => 47, // Numpad *
        0x6B => 48, // Numpad +
        0x6D => 49, // Numpad -
        0x6E => 50, // Numpad .
        0x6F => 51, // Numpad /
        0x70..=0x87 => 52 + (vk - 0x70) as u8,
        0x30..=0x39 => 76 + (vk - 0x30) as u8,
        0x41..=0x5A => 86 + (vk - 0x41) as u8,
        0xBA => 112,
        0xBB => 113,
        0xBC => 114,
        0xBD => 115,
        0xBE => 116,
        0xBF => 117,
        0xC0 => 118,
        0xDB => 119,
        0xDC => 120,
        0xDD => 121,
        0xDE => 122,
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_vk_tap_and_wheel_map_to_cmvs_codes() {
        let bindings = KeyBindings::parse(
            "[KEY_FUNCTION_01]\nKEY_DATA_01=1\n[KEY_FUNCTION_09]\nKEY_DATA_01=24\n",
        )
        .unwrap();
        let mut host = HostInput::default();
        let mut state = InputState::new();
        let mut action = ActionInput::default();

        // Press and release before frame boundary preserves press pulse.
        host.apply(&mut state, 2, 12.0, 24.0, 1, 0.0).unwrap();
        host.apply(&mut state, 3, 12.0, 24.0, 1, 0.0).unwrap();
        host.apply(&mut state, 6, 12.0, 24.0, 0, -1.0).unwrap();
        // Hold both LCONTROL (0xA2) and RCONTROL (0xA3) -> code 24 stays held on first release.
        host.apply(&mut state, 4, 0.0, 0.0, 0xA2, 0.0).unwrap();
        host.apply(&mut state, 4, 0.0, 0.0, 0xA3, 0.0).unwrap();
        host.apply(&mut state, 5, 0.0, 0.0, 0xA2, 0.0).unwrap();
        host.sample(&mut state, &bindings, &mut action);

        assert_eq!(action.pointer(), [12, 24]);
        assert!(action.pressed(0));
        assert!(action.mouse(0)[2]);
        assert!(action.mouse(3)[2]); // wheel down -> code 5 -> mouse(3)
        assert!(action.held(8));
        assert!(!action.released(8));

        host.apply(&mut state, 5, 0.0, 0.0, 0xA3, 0.0).unwrap();
        host.sample(&mut state, &bindings, &mut action);
        assert!(!action.held(8));
        assert!(action.released(8));
    }
}
