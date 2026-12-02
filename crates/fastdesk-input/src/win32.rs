use std::time::{Duration, Instant};

use fastdesk_protocol::{ButtonState, InputEvent, MouseButton};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
};

use crate::keymap::{is_extended_vk, vk_to_scancode};
use crate::{InputError, InputInjector};

/// Safety net timeout: automatically releases a held mouse button only after 2000 ms of
/// complete input/heartbeat silence (prevents dropping legitimate long drags).
pub const BUTTON_SILENCE_TIMEOUT: Duration = Duration::from_millis(2000);

/// Backwards-compatible alias for [`BUTTON_SILENCE_TIMEOUT`].
pub const BUTTON_HOLD_TIMEOUT: Duration = BUTTON_SILENCE_TIMEOUT;

fn button_index(button: MouseButton) -> usize {
    match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

/// Tracks held mouse buttons `[Left, Right, Middle]` and enforces a 2000 ms silence safety-net release.
#[derive(Debug)]
pub struct MouseButtonGuard {
    held: [bool; 3],
    pressed_at: [Option<Instant>; 3],
    last_activity_at: Option<Instant>,
    timeout: Duration,
}

impl Default for MouseButtonGuard {
    fn default() -> Self {
        Self::new(BUTTON_SILENCE_TIMEOUT)
    }
}

impl MouseButtonGuard {
    pub fn new(timeout: Duration) -> Self {
        Self {
            held: [false; 3],
            pressed_at: [None; 3],
            last_activity_at: None,
            timeout,
        }
    }

    pub fn held_buttons(&self) -> [bool; 3] {
        self.held
    }

    /// Records live Client activity (mouse move, wheel, key, button, or `InputHeartbeat`)
    /// so active drags longer than `timeout` are never auto-released mid-drag.
    pub fn touch_activity(&mut self, now: Instant) {
        self.last_activity_at = Some(match self.last_activity_at {
            Some(prev) => prev.max(now),
            None => now,
        });
    }

    /// Updates button state and returns `true` if `SendInput` should be emitted:
    /// - For `Pressed`, always marks held and returns `true`.
    /// - For `Released`, returns `true` ONLY if the button was actually `held == true`
    ///   to prevent duplicate/redundant `UP` injections.
    pub fn on_button(&mut self, button: MouseButton, state: ButtonState, now: Instant) -> bool {
        self.touch_activity(now);
        let idx = button_index(button);
        match state {
            ButtonState::Pressed => {
                self.held[idx] = true;
                self.pressed_at[idx] = Some(now);
                true
            }
            ButtonState::Released => {
                let was_held = self.held[idx];
                self.held[idx] = false;
                self.pressed_at[idx] = None;
                was_held
            }
        }
    }

    /// Returns and clears any held buttons only after `timeout` (2000 ms) of complete silence
    /// across all input and heartbeat channels.
    pub fn release_expired(&mut self, now: Instant) -> Vec<(MouseButton, u64)> {
        let buttons = [MouseButton::Left, MouseButton::Right, MouseButton::Middle];
        let mut expired = Vec::new();
        for (idx, btn) in buttons.into_iter().enumerate() {
            if self.held[idx] {
                if let Some(down_at) = self.pressed_at[idx] {
                    let ref_time = match self.last_activity_at {
                        Some(act) => act.max(down_at),
                        None => down_at,
                    };
                    let silent = now.saturating_duration_since(ref_time);
                    if silent >= self.timeout {
                        self.held[idx] = false;
                        self.pressed_at[idx] = None;
                        expired.push((btn, silent.as_millis() as u64));
                    }
                }
            }
        }
        expired
    }

    pub fn clear_all(&mut self) -> Vec<MouseButton> {
        let buttons = [MouseButton::Left, MouseButton::Right, MouseButton::Middle];
        let mut released = Vec::new();
        for (idx, btn) in buttons.into_iter().enumerate() {
            if self.held[idx] {
                self.held[idx] = false;
                self.pressed_at[idx] = None;
                released.push(btn);
            }
        }
        released
    }
}

/// Win32 `SendInput`-based injector with stuck-key/button guard, 200 ms timeout safety net,
/// and safety toggle.
pub struct Win32InputInjector {
    enabled: bool,
    held_keys: Vec<u16>,
    button_guard: MouseButtonGuard,
}

impl Win32InputInjector {
    /// Creates a new injector. Input is only injected when `enabled` is `true`.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            held_keys: Vec::with_capacity(16),
            button_guard: MouseButtonGuard::default(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn held_buttons(&self) -> [bool; 3] {
        self.button_guard.held_buttons()
    }

    /// Releases any held mouse buttons after `BUTTON_SILENCE_TIMEOUT` (2000 ms) of complete silence.
    pub fn check_button_timeouts(&mut self, now: Instant) -> usize {
        let expired = self.button_guard.release_expired(now);
        let count = expired.len();
        for (btn, silent_ms) in expired {
            tracing::warn!(
                session_id = "input",
                event = "win32_mouse_button_timeout_release",
                button = ?btn,
                silent_ms,
                "Auto-releasing held mouse button after 2000ms of input silence"
            );
            if self.enabled {
                let _ = Self::send_mouse_button(btn, false);
            }
        }
        count
    }

    /// Records live Client input/heartbeat activity on the injector's button guard.
    pub fn record_activity(&mut self, now: Instant) {
        self.button_guard.touch_activity(now);
    }

    /// Injects an `InputEvent` using an explicit timestamp `now` (useful for deterministic timeout checks).
    pub fn inject_at(&mut self, event: &InputEvent, now: Instant) -> Result<(), InputError> {
        if !self.enabled {
            return Ok(());
        }

        if !matches!(
            event,
            InputEvent::MouseButton {
                state: ButtonState::Released,
                ..
            }
        ) {
            self.check_button_timeouts(now);
        }

        match *event {
            InputEvent::MouseMove { x_norm, y_norm } => {
                self.button_guard.touch_activity(now);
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
                let should_inject = self.button_guard.on_button(button, state, now);
                if !should_inject {
                    tracing::debug!(
                        session_id = "input",
                        event = "win32_mouse_button_up_ignored",
                        button = ?button,
                        "Skipped redundant MouseButton::Up because button is not held"
                    );
                    return Ok(());
                }
                tracing::debug!(
                    session_id = "input",
                    event = if pressed {
                        "win32_mouse_button_down"
                    } else {
                        "win32_mouse_button_up"
                    },
                    button = ?button,
                    held_buttons = ?self.button_guard.held_buttons(),
                    "Injecting Win32 mouse button event"
                );
                Self::send_mouse_button(button, pressed)
            }
            InputEvent::MouseWheel { delta_x, delta_y } => {
                self.button_guard.touch_activity(now);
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
                self.button_guard.touch_activity(now);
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
            InputEvent::GamepadAnalog { .. }
            | InputEvent::GamepadButton { .. }
            | InputEvent::GamepadConnected { .. } => {
                // Gamepad state is injected through GamepadInjector (ViGEm), not SendInput,
                // while still keeping client activity fresh.
                self.button_guard.touch_activity(now);
                Ok(())
            }
        }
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
        self.inject_at(event, Instant::now())
    }

    fn release_all(&mut self) -> Result<(), InputError> {
        let released_buttons = self.button_guard.clear_all();
        if !self.enabled {
            self.held_keys.clear();
            return Ok(());
        }

        for vk in self.held_keys.drain(..) {
            let _ = Self::send_key(vk, 0, false);
        }

        for btn in released_buttons {
            let _ = Self::send_mouse_button(btn, false);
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

    #[test]
    fn button_guard_down_then_up_resets_state_cleanly() {
        let mut guard = MouseButtonGuard::default();
        let t0 = Instant::now();

        assert!(guard.on_button(MouseButton::Left, ButtonState::Pressed, t0));
        assert_eq!(guard.held_buttons(), [true, false, false]);

        assert!(guard.on_button(
            MouseButton::Left,
            ButtonState::Released,
            t0 + Duration::from_millis(45),
        ));
        assert_eq!(guard.held_buttons(), [false, false, false]);
        // Duplicate Released is rejected so SendInput(UP) is not emitted twice.
        assert!(!guard.on_button(
            MouseButton::Left,
            ButtonState::Released,
            t0 + Duration::from_millis(60),
        ));
        assert!(guard
            .release_expired(t0 + Duration::from_millis(2500))
            .is_empty());
    }

    #[test]
    fn button_guard_keeps_long_drag_alive_with_activity_and_releases_after_2000ms_silence() {
        let mut guard = MouseButtonGuard::default();
        let t0 = Instant::now();

        assert!(guard.on_button(MouseButton::Left, ButtonState::Pressed, t0));

        // Simulate a 3-second active window drag with periodic activity every 100 ms:
        // button must remain held without premature auto-release!
        for step in 1..=30u64 {
            let now = t0 + Duration::from_millis(step * 100);
            guard.touch_activity(now);
            assert!(
                guard.release_expired(now).is_empty(),
                "active drag must not auto-release at {} ms",
                step * 100
            );
            assert_eq!(guard.held_buttons(), [true, false, false]);
        }

        let last_act = t0 + Duration::from_millis(3000);
        assert!(guard
            .release_expired(last_act + Duration::from_millis(1900))
            .is_empty());

        // After 2000 ms of complete silence, safety net auto-releases Left button.
        let expired = guard.release_expired(last_act + Duration::from_millis(2000));
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, MouseButton::Left);
        assert_eq!(guard.held_buttons(), [false, false, false]);

        // Late Up arriving afterward returns false (no redundant UP sent) and stays reset.
        assert!(!guard.on_button(
            MouseButton::Left,
            ButtonState::Released,
            last_act + Duration::from_millis(2100),
        ));
        assert_eq!(guard.held_buttons(), [false, false, false]);
    }
}
