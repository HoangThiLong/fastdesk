use fastdesk_protocol::{ButtonState, InputEvent, MouseButton};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
};

use crate::keymap::{is_extended_vk, vk_to_scancode};
use crate::{InputError, InputInjector};

/// Win32 `SendInput`-based injector with stuck-key guard and safety toggle.
pub struct Win32InputInjector {
    enabled: bool,
    held_keys: Vec<u16>,
    held_buttons: [bool; 3],
}

impl Win32InputInjector {
    /// Creates a new injector. Input is only injected when `enabled` is `true`.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            held_keys: Vec::with_capacity(16),
            held_buttons: [false; 3],
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn send_single(input: INPUT) -> Result<(), InputError> {
        let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
        if sent != 1 {
            return Err(InputError::InjectionFailed(
                "SendInput did not inject expected event".into(),
            ));
        }
        Ok(())
    }

    fn send_key(vk: u16, scan_code: u16, pressed: bool) -> Result<(), InputError> {
        let scan = if scan_code != 0 {
            scan_code
        } else {
            vk_to_scancode(vk)
        };
        let mut flags = Default::default();
        if is_extended_vk(vk) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }

        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        Self::send_single(input)
    }

    fn send_mouse_button(button: MouseButton, pressed: bool) -> Result<(), InputError> {
        let flags = match (button, pressed) {
            (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
            (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
            (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
            (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
            (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
            (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
        };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        Self::send_single(input)
    }
}

impl InputInjector for Win32InputInjector {
    fn inject(&mut self, event: &InputEvent) -> Result<(), InputError> {
        if !self.enabled {
            return Ok(());
        }

        match *event {
            InputEvent::MouseMove { x_norm, y_norm } => {
                let input = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: i32::from(x_norm),
                            dy: i32::from(y_norm),
                            mouseData: 0,
                            dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                Self::send_single(input)
            }
            InputEvent::MouseButton { button, state } => {
                let pressed = state == ButtonState::Pressed;
                let idx = match button {
                    MouseButton::Left => 0,
                    MouseButton::Right => 1,
                    MouseButton::Middle => 2,
                };
                self.held_buttons[idx] = pressed;
                Self::send_mouse_button(button, pressed)
            }
            InputEvent::MouseWheel { delta_x, delta_y } => {
                if delta_y != 0 {
                    let input = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: 0,
                                dy: 0,
                                mouseData: i32::from(delta_y) as u32,
                                dwFlags: MOUSEEVENTF_WHEEL,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    };
                    Self::send_single(input)?;
                }
                if delta_x != 0 {
                    let input = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: 0,
                                dy: 0,
                                mouseData: i32::from(delta_x) as u32,
                                dwFlags: MOUSEEVENTF_HWHEEL,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    };
                    Self::send_single(input)?;
                }
                Ok(())
            }
            InputEvent::KeyEvent {
                virtual_key,
                scan_code,
                state,
            } => {
                let pressed = state == ButtonState::Pressed;
                if pressed {
                    if !self.held_keys.contains(&virtual_key) && self.held_keys.len() < 32 {
                        self.held_keys.push(virtual_key);
                    }
                } else {
                    self.held_keys.retain(|&k| k != virtual_key);
                }
                Self::send_key(virtual_key, scan_code, pressed)
            }
        }
    }

    fn release_all(&mut self) -> Result<(), InputError> {
        if !self.enabled {
            self.held_keys.clear();
            self.held_buttons = [false; 3];
            return Ok(());
        }

        for vk in self.held_keys.drain(..) {
            let _ = Self::send_key(vk, 0, false);
        }

        let buttons = [MouseButton::Left, MouseButton::Right, MouseButton::Middle];
        for (idx, btn) in buttons.into_iter().enumerate() {
            if self.held_buttons[idx] {
                self.held_buttons[idx] = false;
                let _ = Self::send_mouse_button(btn, false);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_injector_is_noop() {
        let mut inj = Win32InputInjector::new(false);
        assert!(!inj.is_enabled());
        inj.inject(&InputEvent::MouseMove {
            x_norm: 1000,
            y_norm: 2000,
        })
        .expect("noop move");
        inj.inject(&InputEvent::KeyEvent {
            virtual_key: 0x41,
            scan_code: 0x1E,
            state: ButtonState::Pressed,
        })
        .expect("noop key");
        inj.release_all().expect("noop release_all");
    }
}
