/// High-level P2P connection path shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionMode {
    #[default]
    Unknown,
    DirectP2P,
    Relay,
}

impl ConnectionMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Connecting",
            Self::DirectP2P => "Direct P2P",
            Self::Relay => "Relay",
        }
    }
}

/// ICE candidate category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IceCandidateKind {
    #[default]
    Unknown,
    Host,
    Srflx,
    Prflx,
    Relay,
}

impl IceCandidateKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Host => "host",
            Self::Srflx => "srflx",
            Self::Prflx => "prflx",
            Self::Relay => "relay",
        }
    }

    pub fn from_webrtc_type(kind: webrtc::peer_connection::RTCIceCandidateType) -> Self {
        match kind {
            webrtc::peer_connection::RTCIceCandidateType::Host => Self::Host,
            webrtc::peer_connection::RTCIceCandidateType::Srflx => Self::Srflx,
            webrtc::peer_connection::RTCIceCandidateType::Prflx => Self::Prflx,
            webrtc::peer_connection::RTCIceCandidateType::Relay => Self::Relay,
            _ => Self::Unknown,
        }
    }
}

/// Active ICE route details exposed to UI in Task 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IceRouteInfo {
    pub mode: ConnectionMode,
    pub local_type: IceCandidateKind,
    pub remote_type: IceCandidateKind,
}

impl IceRouteInfo {
    /// Formats a compact route summary, e.g. `"Direct P2P (srflx ↔ srflx)"`.
    pub fn display_summary(self) -> String {
        if self.mode == ConnectionMode::Unknown {
            return self.mode.label().to_string();
        }
        format!(
            "{} ({} <-> {})",
            self.mode.label(),
            self.local_type.label(),
            self.remote_type.label()
        )
    }
}

/// Classifies an active local/remote ICE candidate pair as `Direct P2P` or `Relay`.
pub fn classify_candidate_pair(
    local_type: IceCandidateKind,
    remote_type: IceCandidateKind,
) -> IceRouteInfo {
    let mode = if local_type == IceCandidateKind::Relay || remote_type == IceCandidateKind::Relay {
        ConnectionMode::Relay
    } else if local_type == IceCandidateKind::Unknown || remote_type == IceCandidateKind::Unknown {
        ConnectionMode::Unknown
    } else {
        ConnectionMode::DirectP2P
    };

    IceRouteInfo {
        mode,
        local_type,
        remote_type,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_direct_p2p_and_relay_pairs() {
        let host = classify_candidate_pair(IceCandidateKind::Host, IceCandidateKind::Host);
        assert_eq!(host.mode, ConnectionMode::DirectP2P);

        let srflx = classify_candidate_pair(IceCandidateKind::Srflx, IceCandidateKind::Prflx);
        assert_eq!(srflx.mode, ConnectionMode::DirectP2P);
        assert_eq!(srflx.display_summary(), "Direct P2P (srflx <-> prflx)");

        let relay1 = classify_candidate_pair(IceCandidateKind::Relay, IceCandidateKind::Srflx);
        assert_eq!(relay1.mode, ConnectionMode::Relay);

        let relay2 = classify_candidate_pair(IceCandidateKind::Host, IceCandidateKind::Relay);
        assert_eq!(relay2.mode, ConnectionMode::Relay);

        let unknown = classify_candidate_pair(IceCandidateKind::Unknown, IceCandidateKind::Host);
        assert_eq!(unknown.mode, ConnectionMode::Unknown);
    }
}
