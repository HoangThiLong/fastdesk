pub mod signaling;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use signaling::SignalingMessage;

/// Errors produced when encoding or decoding FastDesk wire messages.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("serialization failed: {0}")]
    Encode(#[from] postcard::Error),
}

/// Mouse button identifiers for remote input injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Press or release state for buttons and keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ButtonState {
    Pressed,
    Released,
}

/// Canonical XInput-compatible gamepad buttons (covers Xbox, PlayStation, and generic pads).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GamepadButton {
    South,
    East,
    West,
    North,
    LeftBumper,
    RightBumper,
    LeftThumb,
    RightThumb,
    Start,
    Back,
    Guide,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
}

/// Input events sent from client to host over the realtime control channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Normalized absolute pointer coordinates in `[0..=65535]`.
    MouseMove {
        x_norm: u16,
        y_norm: u16,
    },
    MouseButton {
        button: MouseButton,
        state: ButtonState,
    },
    MouseWheel {
        delta_x: i16,
        delta_y: i16,
    },
    KeyEvent {
        virtual_key: u16,
        scan_code: u16,
        state: ButtonState,
    },
    /// Snapshot of analog sticks and triggers sent on `input-unreliable`.
    GamepadAnalog {
        gamepad_id: u8,
        left_x: i16,
        left_y: i16,
        right_x: i16,
        right_y: i16,
        left_trigger: u8,
        right_trigger: u8,
    },
    /// Gamepad digital button transition sent on `input-reliable`.
    GamepadButton {
        gamepad_id: u8,
        button: GamepadButton,
        state: ButtonState,
    },
    /// Notifies Host when a client gamepad slot connects or disconnects (`input-reliable`).
    GamepadConnected {
        gamepad_id: u8,
        connected: bool,
    },
}

/// Top-level control and signaling messages for Week 1 LAN sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireMessage {
    Hello {
        protocol_version: u16,
        width: u32,
        height: u32,
        fps: u32,
    },
    HelloAck {
        accepted: bool,
        session_id: u64,
    },
    Ping {
        timestamp_us: u64,
    },
    Pong {
        timestamp_us: u64,
    },
    RequestKeyframe,
    Disconnect,
    /// Unreliable latest-only input (used for `MouseMove` and `MouseWheel`).
    Input(InputEvent),
    /// Lightweight reliable input (used for `MouseButton` and `KeyEvent`).
    ReliableInput {
        seq: u32,
        event: InputEvent,
    },
    /// Acknowledgment for `ReliableInput`.
    InputAck {
        seq: u32,
    },
    /// Client-requested target encode bitrate (kbps) sent over reliable DataChannel.
    SetBitrate {
        bitrate_kbps: u32,
    },
    /// Client-requested live video mode (e.g. 1280x720@30 -> 1920x1080@60) over reliable channel.
    SetVideoMode {
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    },
    /// Enables or mutes Host WASAPI loopback audio streaming.
    SetAudioEnabled {
        enabled: bool,
    },
    /// Low-latency 10ms 48kHz Stereo IMA-ADPCM audio packet sent over unreliable channel.
    AudioFrame {
        seq: u32,
        sample_rate: u32,
        channels: u8,
        pred_l: i16,
        idx_l: u8,
        pred_r: i16,
        idx_r: u8,
        data: Vec<u8>,
    },
    /// Periodic 100ms keepalive sent over `input-unreliable` to prevent NAT timeouts
    /// and measure unreliable packet loss via `seq` gaps.
    InputHeartbeat {
        seq: u32,
    },
    /// Delivered by Host over DTLS-encrypted `input-reliable` after user approves trusting
    /// the connected Client device.
    TrustGrant {
        host_device_id: String,
        host_name: String,
        host_pubkey_hex: String,
        room_id: String,
        issued_token: String,
        host_mac: Option<String>,
    },
    /// Updates an already-trusted Host's Wake-on-LAN MAC address over DTLS `input-reliable`.
    HostNetworkInfo {
        host_device_id: String,
        host_mac: String,
    },
    /// Initiates a chunked file transfer over a reliable DataChannel.
    FileOffer {
        transfer_id: u64,
        file_name: String,
        file_size: u64,
        sha256_hex: String,
    },
    /// Accepts or rejects an incoming `FileOffer`.
    FileAccept {
        transfer_id: u64,
        accepted: bool,
        reason: Option<String>,
    },
    /// Delivers a bounded chunk (`<= 16 KiB`) of file payload at `offset`.
    FileChunk {
        transfer_id: u64,
        offset: u64,
        data: Vec<u8>,
    },
    /// Flow-control acknowledgment for bytes durably flushed to disk up to `next_offset`.
    FileAck {
        transfer_id: u64,
        next_offset: u64,
    },
    /// Finalizes a file transfer with the full SHA-256 hex digest for integrity verification.
    FileComplete {
        transfer_id: u64,
        sha256_hex: String,
    },
    /// Cancels or reports failure of an active file transfer.
    FileCancel {
        transfer_id: u64,
        reason: String,
    },
    /// Notifies Client when Host enters/exits a UAC Secure Desktop or whether elevated input is active.
    HostDesktopState {
        uac_active: bool,
        service_elevated: bool,
    },
}

/// Serializes a `WireMessage` into `out` without allocating if capacity suffices.
pub fn encode_message_into(msg: &WireMessage, out: &mut Vec<u8>) -> Result<(), ProtocolError> {
    out.clear();
    let needed = postcard::experimental::serialized_size(msg)?;
    if out.capacity() < needed {
        out.reserve(needed - out.capacity());
    }
    out.resize(needed, 0);
    let used = postcard::to_slice(msg, out)?.len();
    out.truncate(used);
    Ok(())
}

/// Serializes a `WireMessage` into a compact binary buffer.
pub fn encode_message(msg: &WireMessage) -> Result<Vec<u8>, ProtocolError> {
    Ok(postcard::to_allocvec(msg)?)
}

/// Deserializes a `WireMessage` from a binary slice.
pub fn decode_message(bytes: &[u8]) -> Result<WireMessage, ProtocolError> {
    Ok(postcard::from_bytes(bytes)?)
}

/// Converts a normalized `[0.0..=1.0]` coordinate into `[0..=65535]`.
pub fn normalize_to_u16(norm: f32) -> u16 {
    (norm.clamp(0.0, 1.0) * 65535.0).round() as u16
}

/// Maps a client pointer `(px, py)` inside a viewport `(view_w, view_h)` containing
/// an `image-fit: contain` video of `(video_w, video_h)` into normalized `[0..=65535]`
/// video coordinates. Returns `None` if dimensions are invalid or pointer is in letterbox bars.
pub fn map_client_pos_to_video_norm(
    px: f32,
    py: f32,
    view_w: f32,
    view_h: f32,
    video_w: f32,
    video_h: f32,
) -> Option<(u16, u16)> {
    if view_w <= 0.0 || view_h <= 0.0 || video_w <= 0.0 || video_h <= 0.0 {
        return None;
    }

    let view_aspect = view_w / view_h;
    let video_aspect = video_w / video_h;

    let (render_w, render_h, offset_x, offset_y) = if view_aspect > video_aspect {
        // Pillarboxed (black bars on left/right)
        let rh = view_h;
        let rw = rh * video_aspect;
        (rw, rh, (view_w - rw) * 0.5, 0.0)
    } else {
        // Letterboxed (black bars on top/bottom)
        let rw = view_w;
        let rh = rw / video_aspect;
        (rw, rh, 0.0, (view_h - rh) * 0.5)
    };

    let rel_x = px - offset_x;
    let rel_y = py - offset_y;
    if rel_x < 0.0 || rel_x > render_w || rel_y < 0.0 || rel_y > render_h {
        return None;
    }

    let nx = rel_x / render_w;
    let ny = rel_y / render_h;
    Some((normalize_to_u16(nx), normalize_to_u16(ny)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_wire_messages() {
        let samples = [
            WireMessage::Hello {
                protocol_version: 1,
                width: 1280,
                height: 720,
                fps: 30,
            },
            WireMessage::HelloAck {
                accepted: true,
                session_id: 42,
            },
            WireMessage::Ping {
                timestamp_us: 1_234_567,
            },
            WireMessage::Pong {
                timestamp_us: 1_234_567,
            },
            WireMessage::RequestKeyframe,
            WireMessage::Disconnect,
            WireMessage::Input(InputEvent::MouseMove {
                x_norm: 32768,
                y_norm: 16384,
            }),
            WireMessage::Input(InputEvent::MouseButton {
                button: MouseButton::Left,
                state: ButtonState::Pressed,
            }),
            WireMessage::Input(InputEvent::MouseWheel {
                delta_x: 0,
                delta_y: -120,
            }),
            WireMessage::Input(InputEvent::KeyEvent {
                virtual_key: 0x41,
                scan_code: 0x1E,
                state: ButtonState::Pressed,
            }),
            WireMessage::ReliableInput {
                seq: 99,
                event: InputEvent::KeyEvent {
                    virtual_key: 0x0D,
                    scan_code: 0x1C,
                    state: ButtonState::Released,
                },
            },
            WireMessage::InputAck { seq: 99 },
            WireMessage::SetBitrate { bitrate_kbps: 5000 },
            WireMessage::InputHeartbeat { seq: 42 },
            WireMessage::TrustGrant {
                host_device_id: "0123456789abcdef0123456789abcdef".into(),
                host_name: "Home-Desktop".into(),
                host_pubkey_hex: "aa".repeat(32),
                room_id: "fd-012345".into(),
                issued_token: "secret-tok".into(),
                host_mac: Some("AA:BB:CC:DD:EE:FF".into()),
            },
            WireMessage::HostNetworkInfo {
                host_device_id: "0123456789abcdef0123456789abcdef".into(),
                host_mac: "AA:BB:CC:DD:EE:FF".into(),
            },
            WireMessage::Input(InputEvent::GamepadAnalog {
                gamepad_id: 0,
                left_x: -12000,
                left_y: 24500,
                right_x: 0,
                right_y: -32768,
                left_trigger: 128,
                right_trigger: 255,
            }),
            WireMessage::ReliableInput {
                seq: 105,
                event: InputEvent::GamepadButton {
                    gamepad_id: 0,
                    button: GamepadButton::South,
                    state: ButtonState::Pressed,
                },
            },
            WireMessage::ReliableInput {
                seq: 106,
                event: InputEvent::GamepadConnected {
                    gamepad_id: 0,
                    connected: true,
                },
            },
            WireMessage::FileOffer {
                transfer_id: 77,
                file_name: "savegame.zip".into(),
                file_size: 32768,
                sha256_hex: "ab".repeat(32),
            },
            WireMessage::FileAccept {
                transfer_id: 77,
                accepted: true,
                reason: None,
            },
            WireMessage::FileChunk {
                transfer_id: 77,
                offset: 0,
                data: vec![1, 2, 3, 4],
            },
            WireMessage::FileAck {
                transfer_id: 77,
                next_offset: 16384,
            },
            WireMessage::FileComplete {
                transfer_id: 77,
                sha256_hex: "ab".repeat(32),
            },
            WireMessage::FileCancel {
                transfer_id: 77,
                reason: "cancelled by user".into(),
            },
            WireMessage::HostDesktopState {
                uac_active: true,
                service_elevated: true,
            },
            WireMessage::SetVideoMode {
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 12000,
            },
            WireMessage::SetAudioEnabled { enabled: true },
            WireMessage::AudioFrame {
                seq: 12,
                sample_rate: 48_000,
                channels: 2,
                pred_l: -512,
                idx_l: 14,
                pred_r: 512,
                idx_r: 15,
                data: vec![0x3A, 0x7F, 0x12, 0x80],
            },
        ];

        let mut scratch = Vec::with_capacity(64);
        for msg in samples {
            let encoded = encode_message(&msg).expect("encode should succeed");
            let decoded = decode_message(&encoded).expect("decode should succeed");
            assert_eq!(msg, decoded);

            encode_message_into(&msg, &mut scratch).expect("encode_into should succeed");
            let decoded2 = decode_message(&scratch).expect("decode2 should succeed");
            assert_eq!(msg, decoded2);
        }
    }

    #[test]
    fn maps_letterbox_and_pillarbox_coordinates() {
        // Exact 16:9 viewport (1280x720)
        assert_eq!(
            map_client_pos_to_video_norm(640.0, 360.0, 1280.0, 720.0, 1280.0, 720.0),
            Some((32768, 32768))
        );

        // Tall viewport -> letterbox top/bottom bars (1280x920 -> 100px top, 100px bottom)
        assert_eq!(
            map_client_pos_to_video_norm(640.0, 50.0, 1280.0, 920.0, 1280.0, 720.0),
            None
        );
        assert_eq!(
            map_client_pos_to_video_norm(0.0, 100.0, 1280.0, 920.0, 1280.0, 720.0),
            Some((0, 0))
        );
        assert_eq!(
            map_client_pos_to_video_norm(1280.0, 820.0, 1280.0, 920.0, 1280.0, 720.0),
            Some((65535, 65535))
        );

        // Wide viewport -> pillarbox left/right bars (1480x720 -> 100px left, 100px right)
        assert_eq!(
            map_client_pos_to_video_norm(50.0, 360.0, 1480.0, 720.0, 1280.0, 720.0),
            None
        );
        assert_eq!(
            map_client_pos_to_video_norm(740.0, 360.0, 1480.0, 720.0, 1280.0, 720.0),
            Some((32768, 32768))
        );
    }
}
