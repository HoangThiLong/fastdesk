use serde::{Deserialize, Serialize};

/// JSON signaling messages exchanged over the Cloudflare Worker WebSocket room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SignalingMessage {
    RegisterHost {
        host_id: String,
        host_pubkey_hex: String,
    },
    PairRequest {
        device_id: String,
        device_name: String,
        client_pubkey_hex: String,
        /// 6-digit pairing code (empty when authenticating with a trusted token).
        #[serde(default)]
        pairing_code: String,
        /// Existing trusted token for already-paired devices.
        #[serde(default)]
        auth_token: String,
    },
    PairResult {
        accepted: bool,
        #[serde(default)]
        reason: String,
        #[serde(default)]
        issued_token: String,
        #[serde(default)]
        host_pubkey_hex: String,
    },
    Offer {
        sdp: String,
        /// Ed25519 signature over the Host DTLS fingerprint (hex) to prevent signaling MITM.
        dtls_sig_hex: String,
    },
    Answer {
        sdp: String,
        dtls_sig_hex: String,
    },
    IceCandidate {
        candidate: String,
        #[serde(default)]
        sdp_mid: Option<String>,
        #[serde(default)]
        sdp_mline_index: Option<u16>,
    },
    Error {
        message: String,
    },
    Bye,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_signaling_json() {
        let msgs = [
            SignalingMessage::RegisterHost {
                host_id: "host-123".into(),
                host_pubkey_hex: "abcd".into(),
            },
            SignalingMessage::PairRequest {
                device_id: "dev-1".into(),
                device_name: "My Laptop".into(),
                client_pubkey_hex: "ef01".into(),
                pairing_code: "482910".into(),
                auth_token: String::new(),
            },
            SignalingMessage::PairResult {
                accepted: true,
                reason: String::new(),
                issued_token: "tok-xyz".into(),
                host_pubkey_hex: "abcd".into(),
            },
            SignalingMessage::Offer {
                sdp: "v=0...".into(),
                dtls_sig_hex: "sig".into(),
            },
            SignalingMessage::Answer {
                sdp: "v=0...".into(),
                dtls_sig_hex: "sig2".into(),
            },
            SignalingMessage::IceCandidate {
                candidate: "candidate:1 1 UDP 2122252543 1.2.3.4 9000 typ srflx".into(),
                sdp_mid: Some("0".into()),
                sdp_mline_index: Some(0),
            },
            SignalingMessage::Error {
                message: "Room locked".into(),
            },
            SignalingMessage::Bye,
        ];

        for msg in msgs {
            let json = serde_json::to_string(&msg).expect("serialize");
            let parsed: SignalingMessage = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(msg, parsed);
        }
    }
}
