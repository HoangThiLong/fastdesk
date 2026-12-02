use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fastdesk_input::{apply_stick_deadzone, GamepadSnapshot, MAX_GAMEPADS};
use fastdesk_protocol::{ButtonState, GamepadButton, InputEvent};
use fastdesk_ui::MainWindow;
use gilrs::{Axis, Button, EventType, GamepadId, Gilrs};
use slint::Weak;

const STICK_DEADZONE: i16 = 2400;
const ANALOG_EMIT_INTERVAL: Duration = Duration::from_millis(16);

fn map_gilrs_button(btn: Button) -> Option<GamepadButton> {
    match btn {
        Button::South => Some(GamepadButton::South),
        Button::East => Some(GamepadButton::East),
        Button::West => Some(GamepadButton::West),
        Button::North => Some(GamepadButton::North),
        Button::LeftTrigger => Some(GamepadButton::LeftBumper),
        Button::RightTrigger => Some(GamepadButton::RightBumper),
        Button::LeftThumb => Some(GamepadButton::LeftThumb),
        Button::RightThumb => Some(GamepadButton::RightThumb),
        Button::Start => Some(GamepadButton::Start),
        Button::Select => Some(GamepadButton::Back),
        Button::Mode => Some(GamepadButton::Guide),
        Button::DPadUp => Some(GamepadButton::DPadUp),
        Button::DPadDown => Some(GamepadButton::DPadDown),
        Button::DPadLeft => Some(GamepadButton::DPadLeft),
        Button::DPadRight => Some(GamepadButton::DPadRight),
        _ => None,
    }
}

fn norm_axis_to_i16(v: f32) -> i16 {
    let clamped = v.clamp(-1.0, 1.0);
    let raw = if clamped >= 0.0 {
        (clamped * 32767.0).round() as i16
    } else {
        (clamped * 32768.0).round() as i16
    };
    apply_stick_deadzone(raw, STICK_DEADZONE)
}

fn norm_trigger_to_u8(v: f32) -> u8 {
    let scaled = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    if scaled < 10 {
        0
    } else {
        scaled
    }
}

/// Callback sink invoked by [`spawn_gamepad_poller`] whenever controller input should be forwarded.
pub trait GamepadEventSink: Send + Sync + 'static {
    fn is_forwarding_enabled(&self) -> bool;
    fn send_reliable(&self, event: InputEvent);
    fn send_unreliable(&self, event: InputEvent);
}

struct PollerState {
    slots: HashMap<GamepadId, u8>,
    names: HashMap<u8, String>,
    snapshots: [GamepadSnapshot; MAX_GAMEPADS],
    analog_dirty: [bool; MAX_GAMEPADS],
}

impl Default for PollerState {
    fn default() -> Self {
        Self {
            slots: HashMap::new(),
            names: HashMap::new(),
            snapshots: [GamepadSnapshot::default(); MAX_GAMEPADS],
            analog_dirty: [false; MAX_GAMEPADS],
        }
    }
}

impl PollerState {
    fn allocate_slot(&mut self, id: GamepadId, name: String) -> Option<u8> {
        if let Some(&existing) = self.slots.get(&id) {
            self.names.insert(existing, name);
            return Some(existing);
        }
        for slot in 0..MAX_GAMEPADS {
            let s = slot as u8;
            if !self.slots.values().any(|&used| used == s) {
                self.slots.insert(id, s);
                self.names.insert(s, name);
                self.snapshots[slot] = GamepadSnapshot {
                    connected: true,
                    ..Default::default()
                };
                self.analog_dirty[slot] = false;
                return Some(s);
            }
        }
        None
    }

    fn release_slot(&mut self, id: GamepadId) -> Option<u8> {
        let slot = self.slots.remove(&id)?;
        self.names.remove(&slot);
        self.snapshots[usize::from(slot)] = GamepadSnapshot::default();
        self.analog_dirty[usize::from(slot)] = false;
        Some(slot)
    }

    fn status_summary(&self) -> (bool, String) {
        if self.names.is_empty() {
            return (false, "Gamepad: Chưa kết nối".to_string());
        }
        let mut keys: Vec<u8> = self.names.keys().copied().collect();
        keys.sort_unstable();
        let primary = keys
            .first()
            .and_then(|k| self.names.get(k))
            .cloned()
            .unwrap_or_else(|| "Controller".to_string());
        let label = if keys.len() == 1 {
            format!("Gamepad: Đã kết nối ({primary})")
        } else {
            format!("Gamepad: Đã kết nối {} tay cầm ({primary})", keys.len())
        };
        (true, label)
    }
}

fn push_gamepad_ui_status(weak_window: &Weak<MainWindow>, connected: bool, label: String) {
    let w = weak_window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = w.upgrade() {
            win.set_gamepad_connected(connected);
            win.set_gamepad_status_text(label.into());
        }
    });
}

/// Spawns a background thread reading local Xbox/PS/HID gamepads via `gilrs`,
/// updating `ClientView`/`StreamView` status and forwarding events via `sink`.
pub fn spawn_gamepad_poller<S: GamepadEventSink>(
    stop: Arc<AtomicBool>,
    weak_window: Weak<MainWindow>,
    sink: S,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut gilrs = match Gilrs::new() {
            Ok(g) => g,
            Err(err) => {
                tracing::warn!(
                    session_id = "input",
                    event = "gamepad_init_failed",
                    error = %err,
                    "Failed initializing gilrs gamepad listener"
                );
                push_gamepad_ui_status(&weak_window, false, "Gamepad: Không khả dụng".to_string());
                return;
            }
        };

        let mut state = PollerState::default();
        for (id, gp) in gilrs.gamepads() {
            if gp.is_connected() {
                state.allocate_slot(id, gp.name().to_string());
            }
        }
        let (init_conn, init_label) = state.status_summary();
        push_gamepad_ui_status(&weak_window, init_conn, init_label);

        let mut last_analog_emit = Instant::now();
        let mut was_forwarding = false;

        while !stop.load(Ordering::Relaxed) {
            let mut ui_dirty = false;
            let forwarding = sink.is_forwarding_enabled();
            if forwarding && !was_forwarding {
                for &slot in state.slots.values() {
                    sink.send_reliable(InputEvent::GamepadConnected {
                        gamepad_id: slot,
                        connected: true,
                    });
                }
            } else if !forwarding && was_forwarding {
                for &slot in state.slots.values() {
                    sink.send_reliable(InputEvent::GamepadConnected {
                        gamepad_id: slot,
                        connected: false,
                    });
                }
            }
            was_forwarding = forwarding;

            while let Some(ev) = gilrs.next_event() {
                match ev.event {
                    EventType::Connected => {
                        let gp_name = gilrs.gamepad(ev.id).name().to_string();
                        if let Some(slot) = state.allocate_slot(ev.id, gp_name.clone()) {
                            ui_dirty = true;
                            tracing::info!(
                                session_id = "input",
                                event = "gamepad_connected",
                                slot,
                                name = %gp_name,
                                "Local gamepad connected"
                            );
                            if forwarding {
                                sink.send_reliable(InputEvent::GamepadConnected {
                                    gamepad_id: slot,
                                    connected: true,
                                });
                            }
                        }
                    }
                    EventType::Disconnected => {
                        if let Some(slot) = state.release_slot(ev.id) {
                            ui_dirty = true;
                            tracing::info!(
                                session_id = "input",
                                event = "gamepad_disconnected",
                                slot,
                                "Local gamepad disconnected"
                            );
                            if forwarding {
                                sink.send_reliable(InputEvent::GamepadConnected {
                                    gamepad_id: slot,
                                    connected: false,
                                });
                            }
                        }
                    }
                    EventType::ButtonPressed(btn, _) => {
                        if let Some(&slot) = state.slots.get(&ev.id) {
                            let idx = usize::from(slot);
                            if let Some(mapped) = map_gilrs_button(btn) {
                                state.snapshots[idx].set_button(mapped, ButtonState::Pressed);
                                if forwarding {
                                    sink.send_reliable(InputEvent::GamepadButton {
                                        gamepad_id: slot,
                                        button: mapped,
                                        state: ButtonState::Pressed,
                                    });
                                }
                            } else if matches!(btn, Button::LeftTrigger2) {
                                if state.snapshots[idx].left_trigger == 0 {
                                    state.snapshots[idx].left_trigger = 255;
                                    state.analog_dirty[idx] = true;
                                }
                            } else if matches!(btn, Button::RightTrigger2)
                                && state.snapshots[idx].right_trigger == 0
                            {
                                state.snapshots[idx].right_trigger = 255;
                                state.analog_dirty[idx] = true;
                            }
                        }
                    }
                    EventType::ButtonReleased(btn, _) => {
                        if let Some(&slot) = state.slots.get(&ev.id) {
                            let idx = usize::from(slot);
                            if let Some(mapped) = map_gilrs_button(btn) {
                                state.snapshots[idx].set_button(mapped, ButtonState::Released);
                                if forwarding {
                                    sink.send_reliable(InputEvent::GamepadButton {
                                        gamepad_id: slot,
                                        button: mapped,
                                        state: ButtonState::Released,
                                    });
                                }
                            } else if matches!(btn, Button::LeftTrigger2) {
                                if state.snapshots[idx].left_trigger != 0 {
                                    state.snapshots[idx].left_trigger = 0;
                                    state.analog_dirty[idx] = true;
                                }
                            } else if matches!(btn, Button::RightTrigger2)
                                && state.snapshots[idx].right_trigger != 0
                            {
                                state.snapshots[idx].right_trigger = 0;
                                state.analog_dirty[idx] = true;
                            }
                        }
                    }
                    EventType::ButtonChanged(btn, val, _) => {
                        if let Some(&slot) = state.slots.get(&ev.id) {
                            let idx = usize::from(slot);
                            match btn {
                                Button::LeftTrigger2 => {
                                    let next = norm_trigger_to_u8(val);
                                    if state.snapshots[idx].left_trigger != next {
                                        state.snapshots[idx].left_trigger = next;
                                        state.analog_dirty[idx] = true;
                                    }
                                }
                                Button::RightTrigger2 => {
                                    let next = norm_trigger_to_u8(val);
                                    if state.snapshots[idx].right_trigger != next {
                                        state.snapshots[idx].right_trigger = next;
                                        state.analog_dirty[idx] = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    EventType::AxisChanged(axis, val, _) => {
                        if let Some(&slot) = state.slots.get(&ev.id) {
                            let idx = usize::from(slot);
                            let snap = &mut state.snapshots[idx];
                            match axis {
                                Axis::LeftStickX => {
                                    let v = norm_axis_to_i16(val);
                                    if snap.left_x != v {
                                        snap.left_x = v;
                                        state.analog_dirty[idx] = true;
                                    }
                                }
                                Axis::LeftStickY => {
                                    let v = norm_axis_to_i16(val);
                                    if snap.left_y != v {
                                        snap.left_y = v;
                                        state.analog_dirty[idx] = true;
                                    }
                                }
                                Axis::RightStickX => {
                                    let v = norm_axis_to_i16(val);
                                    if snap.right_x != v {
                                        snap.right_x = v;
                                        state.analog_dirty[idx] = true;
                                    }
                                }
                                Axis::RightStickY => {
                                    let v = norm_axis_to_i16(val);
                                    if snap.right_y != v {
                                        snap.right_y = v;
                                        state.analog_dirty[idx] = true;
                                    }
                                }
                                Axis::LeftZ => {
                                    let v = norm_trigger_to_u8((val + 1.0) * 0.5);
                                    if snap.left_trigger != v {
                                        snap.left_trigger = v;
                                        state.analog_dirty[idx] = true;
                                    }
                                }
                                Axis::RightZ => {
                                    let v = norm_trigger_to_u8((val + 1.0) * 0.5);
                                    if snap.right_trigger != v {
                                        snap.right_trigger = v;
                                        state.analog_dirty[idx] = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }

            if ui_dirty {
                let (conn, label) = state.status_summary();
                push_gamepad_ui_status(&weak_window, conn, label);
            }

            if forwarding && last_analog_emit.elapsed() >= ANALOG_EMIT_INTERVAL {
                last_analog_emit = Instant::now();
                for slot in 0..MAX_GAMEPADS {
                    if state.analog_dirty[slot] {
                        state.analog_dirty[slot] = false;
                        let snap = state.snapshots[slot];
                        sink.send_unreliable(InputEvent::GamepadAnalog {
                            gamepad_id: slot as u8,
                            left_x: snap.left_x,
                            left_y: snap.left_y,
                            right_x: snap.right_x,
                            right_y: snap.right_y,
                            left_trigger: snap.left_trigger,
                            right_trigger: snap.right_trigger,
                        });
                    }
                }
            }

            let sleep_ms = if state.slots.is_empty() { 50 } else { 8 };
            std::thread::sleep(Duration::from_millis(sleep_ms));
        }
    })
}
