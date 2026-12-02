use std::fmt;
use std::sync::Arc;

use fastdesk_protocol::{ButtonState, GamepadButton, InputEvent};
use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};

use crate::InputError;

/// Maximum virtual gamepad slots supported concurrently (matches XInput 0..3).
pub const MAX_GAMEPADS: usize = 4;

/// Canonical XInput-compatible gamepad state tracked per virtual controller slot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GamepadSnapshot {
    pub connected: bool,
    pub buttons_mask: u16,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
    pub left_trigger: u8,
    pub right_trigger: u8,
}

impl GamepadSnapshot {
    /// Returns the XInput `XButtons` bitflag for a [`GamepadButton`].
    pub fn button_bit(button: GamepadButton) -> u16 {
        match button {
            GamepadButton::DPadUp => XButtons::UP,
            GamepadButton::DPadDown => XButtons::DOWN,
            GamepadButton::DPadLeft => XButtons::LEFT,
            GamepadButton::DPadRight => XButtons::RIGHT,
            GamepadButton::Start => XButtons::START,
            GamepadButton::Back => XButtons::BACK,
            GamepadButton::LeftThumb => XButtons::LTHUMB,
            GamepadButton::RightThumb => XButtons::RTHUMB,
            GamepadButton::LeftBumper => XButtons::LB,
            GamepadButton::RightBumper => XButtons::RB,
            GamepadButton::Guide => XButtons::GUIDE,
            GamepadButton::South => XButtons::A,
            GamepadButton::East => XButtons::B,
            GamepadButton::West => XButtons::X,
            GamepadButton::North => XButtons::Y,
        }
    }

    pub fn set_button(&mut self, button: GamepadButton, state: ButtonState) {
        let bit = Self::button_bit(button);
        match state {
            ButtonState::Pressed => self.buttons_mask |= bit,
            ButtonState::Released => self.buttons_mask &= !bit,
        }
    }

    pub fn set_analog(
        &mut self,
        left_x: i16,
        left_y: i16,
        right_x: i16,
        right_y: i16,
        left_trigger: u8,
        right_trigger: u8,
    ) {
        self.left_x = left_x;
        self.left_y = left_y;
        self.right_x = right_x;
        self.right_y = right_y;
        self.left_trigger = left_trigger;
        self.right_trigger = right_trigger;
    }

    pub fn clear_inputs(&mut self) {
        self.buttons_mask = 0;
        self.left_x = 0;
        self.left_y = 0;
        self.right_x = 0;
        self.right_y = 0;
        self.left_trigger = 0;
        self.right_trigger = 0;
    }

    pub fn to_vigem_xgamepad(self) -> XGamepad {
        XGamepad {
            buttons: XButtons(self.buttons_mask),
            left_trigger: self.left_trigger,
            right_trigger: self.right_trigger,
            thumb_lx: self.left_x,
            thumb_ly: self.left_y,
            thumb_rx: self.right_x,
            thumb_ry: self.right_y,
        }
    }
}

/// Applies symmetric deadzone scaling to a signed `i16` axis value.
pub fn apply_stick_deadzone(value: i16, deadzone: i16) -> i16 {
    let abs_val = i32::from(value).abs();
    let dz = i32::from(deadzone.max(0));
    if abs_val <= dz {
        0
    } else {
        value
    }
}

/// Backend interface for plugging and updating virtual OS gamepads.
pub trait GamepadBackend: Send {
    fn sync_slot(&mut self, slot: usize, state: GamepadSnapshot) -> Result<(), InputError>;
    fn unplug_slot(&mut self, slot: usize) -> Result<(), InputError>;
    fn is_available(&self) -> bool;
}

/// ViGEmBus-backed virtual Xbox 360 gamepad backend for Windows hosts.
pub struct ViGEmBackend {
    client: Option<Arc<Client>>,
    targets: [Option<Xbox360Wired<Arc<Client>>>; MAX_GAMEPADS],
    init_attempted: bool,
    warned_unavailable: bool,
}

impl Default for ViGEmBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl ViGEmBackend {
    pub fn new() -> Self {
        Self {
            client: None,
            targets: std::array::from_fn(|_| None),
            init_attempted: false,
            warned_unavailable: false,
        }
    }

    fn ensure_connected(&mut self) -> bool {
        if self.client.is_some() {
            return true;
        }
        if self.init_attempted {
            return false;
        }
        self.init_attempted = true;
        match Client::connect() {
            Ok(client) => {
                tracing::info!(
                    session_id = "input",
                    event = "vigem_connected",
                    "Connected to Host ViGEmBus driver for virtual Xbox 360 gamepad"
                );
                self.client = Some(Arc::new(client));
                true
            }
            Err(err) => {
                if !self.warned_unavailable {
                    self.warned_unavailable = true;
                    tracing::warn!(
                        session_id = "input",
                        event = "vigem_unavailable",
                        error = %err,
                        "ViGEmBus driver not available on Host; remote gamepad input ignored until ViGEmBus is installed"
                    );
                }
                false
            }
        }
    }
}

impl GamepadBackend for ViGEmBackend {
    fn sync_slot(&mut self, slot: usize, state: GamepadSnapshot) -> Result<(), InputError> {
        if slot >= MAX_GAMEPADS || !self.ensure_connected() {
            return Ok(());
        }
        if self.targets[slot].is_none() {
            let Some(client) = self.client.as_ref() else {
                return Ok(());
            };
            let mut target = Xbox360Wired::new(client.clone(), TargetId::XBOX360_WIRED);
            target
                .plugin()
                .map_err(|e| InputError::InjectionFailed(format!("ViGEm plugin failed: {e}")))?;
            target.wait_ready().map_err(|e| {
                InputError::InjectionFailed(format!("ViGEm wait_ready failed: {e}"))
            })?;
            tracing::info!(
                session_id = "input",
                event = "vigem_slot_plugged",
                slot,
                "Plugged virtual Xbox 360 controller on Host"
            );
            self.targets[slot] = Some(target);
        }
        if let Some(target) = self.targets[slot].as_mut() {
            target
                .update(&state.to_vigem_xgamepad())
                .map_err(|e| InputError::InjectionFailed(format!("ViGEm update failed: {e}")))?;
        }
        Ok(())
    }

    fn unplug_slot(&mut self, slot: usize) -> Result<(), InputError> {
        if slot >= MAX_GAMEPADS {
            return Ok(());
        }
        if let Some(mut target) = self.targets[slot].take() {
            let _ = target.update(&XGamepad::default());
            let _ = target.unplug();
            tracing::info!(
                session_id = "input",
                event = "vigem_slot_unplugged",
                slot,
                "Unplugged virtual Xbox 360 controller on Host"
            );
        }
        Ok(())
    }

    fn is_available(&self) -> bool {
        self.client.is_some()
    }
}

impl Drop for ViGEmBackend {
    fn drop(&mut self) {
        for slot in 0..MAX_GAMEPADS {
            let _ = self.unplug_slot(slot);
        }
    }
}

/// Stateful virtual gamepad injector that maintains canonical slot snapshots and drives a [`GamepadBackend`].
pub struct GamepadInjector<B: GamepadBackend = ViGEmBackend> {
    enabled: bool,
    slots: [GamepadSnapshot; MAX_GAMEPADS],
    backend: B,
}

impl<B: GamepadBackend> fmt::Debug for GamepadInjector<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GamepadInjector")
            .field("enabled", &self.enabled)
            .field("slots", &self.slots)
            .finish()
    }
}

impl GamepadInjector<ViGEmBackend> {
    pub fn new(enabled: bool) -> Self {
        Self::with_backend(enabled, ViGEmBackend::new())
    }
}

impl<B: GamepadBackend> GamepadInjector<B> {
    pub fn with_backend(enabled: bool, backend: B) -> Self {
        Self {
            enabled,
            slots: [GamepadSnapshot::default(); MAX_GAMEPADS],
            backend,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            let _ = self.release_all();
        }
    }

    pub fn slot_state(&self, slot: u8) -> GamepadSnapshot {
        self.slots
            .get(usize::from(slot))
            .copied()
            .unwrap_or_default()
    }

    /// Injects gamepad events (`GamepadAnalog`, `GamepadButton`, `GamepadConnected`).
    /// Returns `Ok(true)` if the event was a gamepad event, `Ok(false)` otherwise.
    pub fn inject(&mut self, event: &InputEvent) -> Result<bool, InputError> {
        let slot_idx = match *event {
            InputEvent::GamepadAnalog { gamepad_id, .. }
            | InputEvent::GamepadButton { gamepad_id, .. }
            | InputEvent::GamepadConnected { gamepad_id, .. } => usize::from(gamepad_id),
            _ => return Ok(false),
        };
        if slot_idx >= MAX_GAMEPADS {
            return Ok(true);
        }
        if !self.enabled {
            return Ok(true);
        }

        match *event {
            InputEvent::GamepadConnected { connected, .. } => {
                if connected {
                    self.slots[slot_idx].connected = true;
                    self.slots[slot_idx].clear_inputs();
                    self.backend.sync_slot(slot_idx, self.slots[slot_idx])?;
                } else {
                    self.slots[slot_idx] = GamepadSnapshot::default();
                    self.backend.unplug_slot(slot_idx)?;
                }
            }
            InputEvent::GamepadAnalog {
                left_x,
                left_y,
                right_x,
                right_y,
                left_trigger,
                right_trigger,
                ..
            } => {
                self.slots[slot_idx].connected = true;
                self.slots[slot_idx].set_analog(
                    left_x,
                    left_y,
                    right_x,
                    right_y,
                    left_trigger,
                    right_trigger,
                );
                self.backend.sync_slot(slot_idx, self.slots[slot_idx])?;
            }
            InputEvent::GamepadButton { button, state, .. } => {
                self.slots[slot_idx].connected = true;
                self.slots[slot_idx].set_button(button, state);
                self.backend.sync_slot(slot_idx, self.slots[slot_idx])?;
            }
            _ => unreachable!(),
        }

        Ok(true)
    }

    /// Resets held inputs and unplugs all active virtual controllers (called on disconnect or disable).
    pub fn release_all(&mut self) -> Result<(), InputError> {
        for slot in 0..MAX_GAMEPADS {
            if self.slots[slot].connected {
                self.slots[slot] = GamepadSnapshot::default();
                self.backend.unplug_slot(slot)?;
            }
        }
        Ok(())
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockGamepadBackend {
        synced: Vec<(usize, GamepadSnapshot)>,
        unplugged: Vec<usize>,
    }

    impl GamepadBackend for MockGamepadBackend {
        fn sync_slot(&mut self, slot: usize, state: GamepadSnapshot) -> Result<(), InputError> {
            self.synced.push((slot, state));
            Ok(())
        }

        fn unplug_slot(&mut self, slot: usize) -> Result<(), InputError> {
            self.unplugged.push(slot);
            Ok(())
        }

        fn is_available(&self) -> bool {
            true
        }
    }

    #[test]
    fn deadzone_scales_small_stick_noise_to_zero() {
        assert_eq!(apply_stick_deadzone(1200, 2400), 0);
        assert_eq!(apply_stick_deadzone(-2400, 2400), 0);
        assert_eq!(apply_stick_deadzone(2500, 2400), 2500);
        assert_eq!(apply_stick_deadzone(-32768, 2400), -32768);
    }

    #[test]
    fn injects_buttons_and_analog_then_unplugs_on_release_all() {
        let mut inj = GamepadInjector::with_backend(true, MockGamepadBackend::default());

        assert!(inj
            .inject(&InputEvent::GamepadConnected {
                gamepad_id: 0,
                connected: true
            })
            .expect("connect ok"));
        assert!(inj
            .inject(&InputEvent::GamepadButton {
                gamepad_id: 0,
                button: GamepadButton::South,
                state: ButtonState::Pressed,
            })
            .expect("btn press ok"));
        assert!(inj
            .inject(&InputEvent::GamepadAnalog {
                gamepad_id: 0,
                left_x: 15000,
                left_y: -8000,
                right_x: 0,
                right_y: 0,
                left_trigger: 200,
                right_trigger: 100,
            })
            .expect("analog ok"));

        let snap = inj.slot_state(0);
        assert!(snap.connected);
        assert_ne!(snap.buttons_mask & XButtons::A, 0);
        assert_eq!(snap.left_x, 15000);
        assert_eq!(snap.left_trigger, 200);

        inj.release_all().expect("release_all ok");
        assert!(!inj.slot_state(0).connected);
        assert_eq!(inj.slot_state(0).buttons_mask, 0);
        assert_eq!(inj.backend().unplugged, vec![0]);
    }
}
