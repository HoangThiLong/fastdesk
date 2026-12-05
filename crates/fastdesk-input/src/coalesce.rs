use std::time::{Duration, Instant};

use fastdesk_protocol::{InputEvent, WireMessage};

/// Gaming-grade coalescing window (8 ms = 125 Hz pointer rate).
pub const MOUSE_COALESCE_INTERVAL: Duration = Duration::from_millis(8);

/// Keepalive interval sent over `input-unreliable` to prevent NAT mapping timeouts.
pub const INPUT_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(100);

/// WebRTC DataChannel policy used for a given input or control message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputChannelKind {
    Unreliable,
    Reliable,
}

impl InputChannelKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unreliable => "input-unreliable",
            Self::Reliable => "input-reliable",
        }
    }
}

/// Classifies an [`InputEvent`] into `input-unreliable` (move/wheel/analog) or `input-reliable` (clicks/keys/buttons).
pub fn classify_input_channel(event: &InputEvent) -> InputChannelKind {
    match event {
        InputEvent::MouseMove { .. }
        | InputEvent::MouseWheel { .. }
        | InputEvent::GamepadAnalog { .. } => InputChannelKind::Unreliable,
        InputEvent::MouseButton { .. }
        | InputEvent::KeyEvent { .. }
        | InputEvent::GamepadButton { .. }
        | InputEvent::GamepadConnected { .. } => InputChannelKind::Reliable,
    }
}

/// Returns `true` when `msg` belongs to a chunked file transfer flow.
pub fn is_file_transfer_message(msg: &WireMessage) -> bool {
    matches!(
        msg,
        WireMessage::FileOffer { .. }
            | WireMessage::FileAccept { .. }
            | WireMessage::FileChunk { .. }
            | WireMessage::FileAck { .. }
            | WireMessage::FileComplete { .. }
            | WireMessage::FileCancel { .. }
    )
}

/// Classifies a [`WireMessage`] into its target WebRTC DataChannel.
pub fn classify_wire_message_channel(msg: &WireMessage) -> InputChannelKind {
    match msg {
        WireMessage::Input(ev) => classify_input_channel(ev),
        WireMessage::InputHeartbeat { .. } | WireMessage::AudioFrame { .. } => {
            InputChannelKind::Unreliable
        }
        WireMessage::Hello { .. }
        | WireMessage::HelloAck { .. }
        | WireMessage::Ping { .. }
        | WireMessage::Pong { .. }
        | WireMessage::RequestKeyframe
        | WireMessage::Disconnect
        | WireMessage::ReliableInput { .. }
        | WireMessage::InputAck { .. }
        | WireMessage::SetBitrate { .. }
        | WireMessage::SetVideoMode { .. }
        | WireMessage::SetAudioEnabled { .. }
        | WireMessage::TrustGrant { .. }
        | WireMessage::HostNetworkInfo { .. }
        | WireMessage::FileOffer { .. }
        | WireMessage::FileAccept { .. }
        | WireMessage::FileChunk { .. }
        | WireMessage::FileAck { .. }
        | WireMessage::FileComplete { .. }
        | WireMessage::FileCancel { .. }
        | WireMessage::HostDesktopState { .. } => InputChannelKind::Reliable,
    }
}

/// Coalesces rapid `MouseMove` events within a 16 ms window to cut SCTP/DTLS packet overhead.
///
/// Uses leading-edge immediate emit when idle (>= 16 ms since last flush) so the first pointer
/// motion pays 0 ms coalescing delay, while merging all subsequent moves during the 16 ms window
/// into a single latest coordinate packet.
#[derive(Debug)]
pub struct MouseMoveCoalescer {
    interval: Duration,
    last_flushed_at: Option<Instant>,
    pending: Option<(u16, u16)>,
    coalesced_merged: u64,
}

impl Default for MouseMoveCoalescer {
    fn default() -> Self {
        Self::new(MOUSE_COALESCE_INTERVAL)
    }
}

impl MouseMoveCoalescer {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_flushed_at: None,
            pending: None,
            coalesced_merged: 0,
        }
    }

    /// Records a pointer position. Returns `Some((x, y))` immediately if the 16 ms window is open;
    /// otherwise buffers the latest position and returns `None`.
    pub fn push(&mut self, x_norm: u16, y_norm: u16, now: Instant) -> Option<(u16, u16)> {
        let ready = self
            .last_flushed_at
            .is_none_or(|t| now.saturating_duration_since(t) >= self.interval);
        if ready {
            if self.pending.take().is_some() {
                self.coalesced_merged += 1;
            }
            self.last_flushed_at = Some(now);
            return Some((x_norm, y_norm));
        }

        if self.pending.is_some() {
            self.coalesced_merged += 1;
        }
        self.pending = Some((x_norm, y_norm));
        None
    }

    /// Pops the buffered latest pointer position once the 16 ms window has elapsed.
    pub fn pop_ready(&mut self, now: Instant) -> Option<(u16, u16)> {
        self.pending?;
        let ready = self
            .last_flushed_at
            .is_none_or(|t| now.saturating_duration_since(t) >= self.interval);
        if ready {
            self.last_flushed_at = Some(now);
            self.pending.take()
        } else {
            None
        }
    }

    /// Immediately drains any buffered pointer position (e.g. before dispatching a mouse click).
    pub fn force_flush(&mut self, now: Instant) -> Option<(u16, u16)> {
        let pos = self.pending.take()?;
        self.last_flushed_at = Some(now);
        Some(pos)
    }

    /// Drains any buffered pointer position after a button release and clears the 16 ms cooldown
    /// so the next post-release `MouseMove` transmits with 0 ms delay.
    pub fn flush_and_reset_after_release(&mut self) -> Option<(u16, u16)> {
        self.last_flushed_at = None;
        self.pending.take()
    }

    /// Resets the 16 ms cooldown so the next `MouseMove` transmits immediately.
    pub fn reset_cooldown(&mut self) {
        self.last_flushed_at = None;
    }

    /// Total number of intermediate `MouseMove` events absorbed by coalescing.
    pub fn coalesced_count(&self) -> u64 {
        self.coalesced_merged
    }
}

/// Estimates packet loss on an unordered/unreliable sequence stream while tolerating reordering.
#[derive(Debug, Default)]
pub struct UnreliableLossTracker {
    base_seq: Option<u32>,
    max_seq: u32,
    received: u64,
}

impl UnreliableLossTracker {
    pub fn record_seq(&mut self, seq: u32) -> (u64, u64) {
        self.received += 1;
        match self.base_seq {
            None => {
                self.base_seq = Some(seq);
                self.max_seq = seq;
            }
            Some(_) => {
                if (seq.wrapping_sub(self.max_seq) as i32) > 0 {
                    self.max_seq = seq;
                }
            }
        }
        let lost = self.estimated_lost();
        (self.received, lost)
    }

    pub fn received(&self) -> u64 {
        self.received
    }

    pub fn estimated_lost(&self) -> u64 {
        let Some(base) = self.base_seq else {
            return 0;
        };
        let expected = u64::from(self.max_seq.wrapping_sub(base)) + 1;
        expected.saturating_sub(self.received)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastdesk_protocol::{ButtonState, MouseButton};

    #[test]
    fn classifies_move_and_wheel_as_unreliable_and_click_key_as_reliable() {
        assert_eq!(
            classify_input_channel(&InputEvent::MouseMove {
                x_norm: 100,
                y_norm: 200
            }),
            InputChannelKind::Unreliable
        );
        assert_eq!(
            classify_input_channel(&InputEvent::MouseWheel {
                delta_x: 0,
                delta_y: -120
            }),
            InputChannelKind::Unreliable
        );
        assert_eq!(
            classify_input_channel(&InputEvent::MouseButton {
                button: MouseButton::Left,
                state: ButtonState::Pressed
            }),
            InputChannelKind::Reliable
        );
        assert_eq!(
            classify_input_channel(&InputEvent::KeyEvent {
                virtual_key: 0x41,
                scan_code: 0x1E,
                state: ButtonState::Pressed
            }),
            InputChannelKind::Reliable
        );
        assert_eq!(
            classify_wire_message_channel(&WireMessage::InputHeartbeat { seq: 1 }),
            InputChannelKind::Unreliable
        );
        assert_eq!(
            classify_wire_message_channel(&WireMessage::Input(InputEvent::MouseWheel {
                delta_x: 0,
                delta_y: 120
            })),
            InputChannelKind::Unreliable
        );
    }

    #[test]
    fn coalesces_mouse_moves_within_16ms_window_and_flushes_latest() {
        let mut coalescer = MouseMoveCoalescer::default();
        let t0 = Instant::now();

        // First move emits immediately (leading edge)
        assert_eq!(coalescer.push(10, 20, t0), Some((10, 20)));
        assert_eq!(coalescer.coalesced_count(), 0);

        // Next 6 moves within 6 ms merge into the pending slot
        for i in 1..=6u16 {
            let now = t0 + Duration::from_millis(u64::from(i));
            assert_eq!(coalescer.push(10 + i * 10, 20 + i * 10, now), None);
        }
        assert_eq!(coalescer.coalesced_count(), 5);

        // Before 8 ms expires, nothing is ready
        assert_eq!(coalescer.pop_ready(t0 + Duration::from_millis(7)), None);

        // At 8 ms, only the latest coordinate (70, 80) flushes
        assert_eq!(
            coalescer.pop_ready(t0 + Duration::from_millis(8)),
            Some((70, 80))
        );
        assert_eq!(coalescer.pop_ready(t0 + Duration::from_millis(16)), None);
    }

    #[test]
    fn force_flush_drains_latest_move_before_click() {
        let mut coalescer = MouseMoveCoalescer::default();
        let t0 = Instant::now();

        assert_eq!(coalescer.push(1, 1, t0), Some((1, 1)));
        assert_eq!(
            coalescer.push(500, 600, t0 + Duration::from_millis(4)),
            None
        );
        assert_eq!(
            coalescer.force_flush(t0 + Duration::from_millis(5)),
            Some((500, 600))
        );
        assert_eq!(coalescer.force_flush(t0 + Duration::from_millis(6)), None);
    }

    #[test]
    fn flush_after_release_drains_pending_and_resets_cooldown() {
        let mut coalescer = MouseMoveCoalescer::default();
        let t0 = Instant::now();

        assert_eq!(coalescer.push(10, 10, t0), Some((10, 10)));
        assert_eq!(
            coalescer.push(200, 300, t0 + Duration::from_millis(3)),
            None
        );
        assert_eq!(coalescer.flush_and_reset_after_release(), Some((200, 300)));
        // Next move immediately after release is not blocked by the 16 ms window.
        assert_eq!(
            coalescer.push(250, 350, t0 + Duration::from_millis(4)),
            Some((250, 350))
        );
    }

    #[test]
    fn loss_tracker_tolerates_reordering_and_counts_drops() {
        let mut tracker = UnreliableLossTracker::default();
        assert_eq!(tracker.record_seq(10), (1, 0));
        assert_eq!(tracker.record_seq(12), (2, 1));
        // Out-of-order seq 11 arrives -> 0 drops!
        assert_eq!(tracker.record_seq(11), (3, 0));
        // Seq 13 and 14 lost -> seq 15 arrives
        assert_eq!(tracker.record_seq(15), (4, 2));
    }

    #[test]
    fn classifies_gamepad_analog_unreliable_and_buttons_reliable() {
        use fastdesk_protocol::{ButtonState, GamepadButton};

        let analog = InputEvent::GamepadAnalog {
            gamepad_id: 0,
            left_x: 1000,
            left_y: -2000,
            right_x: 0,
            right_y: 0,
            left_trigger: 10,
            right_trigger: 20,
        };
        assert_eq!(
            classify_input_channel(&analog),
            InputChannelKind::Unreliable
        );
        assert_eq!(
            classify_wire_message_channel(&WireMessage::Input(analog)),
            InputChannelKind::Unreliable
        );

        let btn = InputEvent::GamepadButton {
            gamepad_id: 0,
            button: GamepadButton::South,
            state: ButtonState::Pressed,
        };
        assert_eq!(classify_input_channel(&btn), InputChannelKind::Reliable);
        assert_eq!(
            classify_wire_message_channel(&WireMessage::Input(btn)),
            InputChannelKind::Reliable
        );

        let conn = InputEvent::GamepadConnected {
            gamepad_id: 0,
            connected: true,
        };
        assert_eq!(classify_input_channel(&conn), InputChannelKind::Reliable);

        assert!(is_file_transfer_message(&WireMessage::FileChunk {
            transfer_id: 1,
            offset: 0,
            data: vec![1, 2],
        }));
        assert_eq!(
            classify_wire_message_channel(&WireMessage::FileAck {
                transfer_id: 1,
                next_offset: 16384
            }),
            InputChannelKind::Reliable
        );
    }
}
