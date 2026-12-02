pub mod coalesce;
pub mod gamepad;
pub mod keymap;
pub mod win32;

use fastdesk_protocol::InputEvent;
use thiserror::Error;

pub use coalesce::{
    classify_input_channel, classify_wire_message_channel, is_file_transfer_message,
    InputChannelKind, MouseMoveCoalescer, UnreliableLossTracker, INPUT_HEARTBEAT_INTERVAL,
    MOUSE_COALESCE_INTERVAL,
};
pub use gamepad::{
    apply_stick_deadzone, GamepadBackend, GamepadInjector, GamepadSnapshot, ViGEmBackend,
    MAX_GAMEPADS,
};
pub use keymap::{is_extended_vk, slint_key_to_vk, slint_key_to_vk_with_modifiers, vk_to_scancode};
pub use win32::{
    MouseButtonGuard, Win32InputInjector, BUTTON_HOLD_TIMEOUT, BUTTON_SILENCE_TIMEOUT,
};

/// Errors emitted when injecting local OS input events.
#[derive(Debug, Error)]
pub enum InputError {
    #[error("input injection failed: {0}")]
    InjectionFailed(String),
}

/// Abstraction over OS input injection (Win32 SendInput).
pub trait InputInjector: Send {
    fn inject(&mut self, event: &InputEvent) -> Result<(), InputError>;
    fn release_all(&mut self) -> Result<(), InputError>;
}
