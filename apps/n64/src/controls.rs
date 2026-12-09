use n64_headless_core::ControllerState;
use trueos::input::{
    KEYBOARD_OUTPUT_FLAG_PRESS, KEYBOARD_OUTPUT_KIND_DEVICE_LOST, KEYBOARD_OUTPUT_KIND_PHYSICAL,
    TrueosKeyboardOutputEvent,
};
use trueos::ui4_scene::KeyboardState;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Bindings {
    stick_up: Option<u8>,
    stick_down: Option<u8>,
    stick_left: Option<u8>,
    stick_right: Option<u8>,
    button_a: Option<u8>,
    button_b: Option<u8>,
    button_z: Option<u8>,
    button_start: Option<u8>,
    button_l: Option<u8>,
    button_r: Option<u8>,
    c_up: Option<u8>,
    c_down: Option<u8>,
    c_left: Option<u8>,
    c_right: Option<u8>,
    dpad_up: Option<u8>,
    dpad_down: Option<u8>,
    dpad_left: Option<u8>,
    dpad_right: Option<u8>,
}

pub const PLAYER_ONE_BINDINGS: Bindings =
    include!(concat!(env!("OUT_DIR"), "/player_one_bindings.rs"));

pub struct KeyboardSample {
    keyboard: Option<KeyboardState>,
    pressed: [u32; 8],
}

impl KeyboardSample {
    pub fn new(keyboard: Option<KeyboardState>) -> Self {
        Self {
            keyboard,
            pressed: [0; 8],
        }
    }

    pub fn event(&mut self, event: &TrueosKeyboardOutputEvent) {
        let Some(keyboard) = &self.keyboard else {
            return;
        };
        if (event.controller_id, event.slot_id, event.ep_target)
            != (keyboard.controller_id, keyboard.slot_id, keyboard.ep_target)
        {
            return;
        }
        if event.kind == KEYBOARD_OUTPUT_KIND_DEVICE_LOST {
            self.pressed = [0; 8];
        } else if event.kind == KEYBOARD_OUTPUT_KIND_PHYSICAL
            && event.flags & KEYBOARD_OUTPUT_FLAG_PRESS != 0
            && event.key_code < 256
        {
            let key = usize::from(event.key_code);
            self.pressed[key / 32] |= 1 << (key % 32);
        }
    }

    fn down(&self, key: Option<u8>) -> bool {
        key.is_some_and(|key| {
            self.keyboard.as_ref().is_some_and(|keyboard| {
                keyboard.is_down(key)
                    || self.pressed[usize::from(key) / 32] & (1 << (key % 32)) != 0
            })
        })
    }

    pub fn controller(&self, bindings: &Bindings) -> ControllerState {
        let mut buttons = 0;
        for (key, button) in [
            (bindings.button_a, ControllerState::A),
            (bindings.button_b, ControllerState::B),
            (bindings.button_z, ControllerState::Z),
            (bindings.button_start, ControllerState::START),
            (bindings.button_l, ControllerState::L),
            (bindings.button_r, ControllerState::R),
            (bindings.c_up, ControllerState::C_UP),
            (bindings.c_down, ControllerState::C_DOWN),
            (bindings.c_left, ControllerState::C_LEFT),
            (bindings.c_right, ControllerState::C_RIGHT),
            (bindings.dpad_up, ControllerState::D_UP),
            (bindings.dpad_down, ControllerState::D_DOWN),
            (bindings.dpad_left, ControllerState::D_LEFT),
            (bindings.dpad_right, ControllerState::D_RIGHT),
        ] {
            if self.down(key) {
                buttons |= button;
            }
        }
        let x =
            i8::from(self.down(bindings.stick_right)) - i8::from(self.down(bindings.stick_left));
        let y = i8::from(self.down(bindings.stick_up)) - i8::from(self.down(bindings.stick_down));
        let magnitude = if x != 0 && y != 0 { 70 } else { 85 };
        ControllerState {
            buttons,
            stick_x: x * magnitude,
            stick_y: y * magnitude,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bindings() -> Bindings {
        Bindings {
            stick_up: Some(0x1a),
            stick_down: Some(0x16),
            stick_left: Some(0x04),
            stick_right: Some(0x07),
            button_a: Some(0x2c),
            button_b: Some(0x0c),
            button_z: Some(0x1d),
            button_start: Some(0x28),
            button_l: Some(0x18),
            button_r: Some(0x12),
            c_up: Some(0x0e),
            c_down: Some(0x0d),
            c_left: Some(0x0b),
            c_right: Some(0x0f),
            dpad_up: Some(0x52),
            dpad_down: Some(0x51),
            dpad_left: Some(0x50),
            dpad_right: Some(0x4f),
        }
    }

    fn keyboard(keys: &[u8]) -> KeyboardState {
        let mut state = KeyboardState {
            controller_id: 1,
            slot_id: 2,
            ep_target: 3,
            combo_id: 4,
            modifiers: 0,
            source_kind: 0,
            virtual_keyboard: false,
            keys: [0; 6],
            ascii: [0; 6],
            key_down_bits: [0; 8],
        };
        for &key in keys {
            state.key_down_bits[usize::from(key) / 32] |= 1 << (key % 32);
        }
        state
    }

    #[test]
    fn maps_buttons_and_bounded_stick_with_opposites_cancelled() {
        let sample = KeyboardSample::new(Some(keyboard(&[
            0x2c, 0x0c, 0x1d, 0x28, 0x18, 0x12, 0x0b, 0x0d, 0x0e, 0x0f, 0x1a, 0x07, 0x4f, 0x50,
            0x51, 0x52,
        ])));
        assert_eq!(
            sample.controller(&bindings()),
            ControllerState {
                buttons: 0xff3f,
                stick_x: 70,
                stick_y: 70,
            }
        );
        let sample = KeyboardSample::new(Some(keyboard(&[0x1a, 0x16, 0x04])));
        assert_eq!(
            (
                sample.controller(&bindings()).stick_x,
                sample.controller(&bindings()).stick_y
            ),
            (-85, 0)
        );
        assert_eq!(
            KeyboardSample::new(None).controller(&bindings()),
            ControllerState::default()
        );
    }

    #[test]
    fn custom_and_unbound_keys_change_the_controller() {
        let mut bindings = bindings();
        bindings.button_a = Some(0x1b);
        bindings.stick_up = None;
        let sample = KeyboardSample::new(Some(keyboard(&[0x1b, 0x1a, 0x2c])));
        assert_eq!(
            sample.controller(&bindings),
            ControllerState {
                buttons: ControllerState::A,
                stick_x: 0,
                stick_y: 0
            }
        );
        assert_eq!(
            KeyboardSample::new(Some(keyboard(&[0x2c]))).controller(&bindings),
            ControllerState::default()
        );
    }

    #[test]
    fn catches_short_presses_only_from_selected_keyboard_and_clears_after_loss() {
        let mut sample = KeyboardSample::new(Some(keyboard(&[])));
        let mut event = TrueosKeyboardOutputEvent {
            controller_id: 1,
            slot_id: 2,
            ep_target: 9,
            kind: KEYBOARD_OUTPUT_KIND_PHYSICAL,
            key_code: 0x2c,
            flags: KEYBOARD_OUTPUT_FLAG_PRESS,
            ..Default::default()
        };
        sample.event(&event);
        assert_eq!(sample.controller(&bindings()).buttons, 0);
        event.ep_target = 3;
        sample.event(&event);
        event.flags = 0;
        sample.event(&event);
        assert_eq!(sample.controller(&bindings()).buttons, ControllerState::A);
        event.kind = KEYBOARD_OUTPUT_KIND_DEVICE_LOST;
        sample.event(&event);
        assert_eq!(sample.controller(&bindings()), ControllerState::default());
        assert_eq!(
            KeyboardSample::new(Some(keyboard(&[]))).controller(&bindings()),
            ControllerState::default()
        );
    }
}
