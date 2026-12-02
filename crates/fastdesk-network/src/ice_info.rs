use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

/// Returns `true` if `ip` is private, loopback, link-local, unspecified, or ULA.
pub fn is_private_or_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || is_cgnat_v4(v4)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || is_link_local_v6(v6)
                || is_unique_local_v6(v6)
        }
    }
}

fn is_cgnat_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

fn is_link_local_v6(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

fn is_unique_local_v6(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

/// Formats an IP address for ICE diagnostic logs: local/private IPs stay intact,
/// while public IPs are partially redacted (e.g., `1.54.x.x` or `2001:4860::x:x`).
pub fn format_diagnostic_ip(ip_str: &str) -> (String, &'static str) {
    let cleaned = ip_str.split('%').next().unwrap_or(ip_str).trim();
    let Ok(ip) = cleaned.parse::<IpAddr>() else {
        return ("unknown".to_string(), "unknown");
    };
    if is_private_or_local_ip(ip) {
        return (cleaned.to_string(), "local");
    }
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            (format!("{}.{}.x.x", o[0], o[1]), "public")
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            (format!("{:x}:{:x}::x:x", s[0], s[1]), "public")
        }
    }
}

/// Local network interface discovered at startup for ICE diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterfaceInfo {
    pub name: String,
    pub ip: IpAddr,
    pub has_default_route: bool,
    pub is_up: bool,
}

const VIRTUAL_ADAPTER_KEYWORDS: &[&str] = &[
    "vethernet",
    "vmware",
    "vmnet",
    "virtualbox",
    "hyper-v",
    "wsl",
    "docker",
    "loopback",
    "bluetooth",
];

/// Returns `Some(reason)` if this interface should be excluded from ICE candidate gathering.
pub fn interface_filter_reason(iface: &NetworkInterfaceInfo) -> Option<&'static str> {
    if !iface.is_up {
        return Some("not_up");
    }
    let low = iface.name.to_ascii_lowercase();
    if VIRTUAL_ADAPTER_KEYWORDS.iter().any(|kw| low.contains(kw)) {
        return Some("virtual_adapter");
    }
    if iface.ip.is_unspecified() || iface.ip.is_loopback() {
        return Some("loopback_or_unspecified");
    }
    if let IpAddr::V6(v6) = iface.ip {
        if is_link_local_v6(v6) {
            return Some("ipv6_link_local");
        }
    }
    if let IpAddr::V4(v4) = iface.ip {
        if v4.is_link_local() {
            return Some("ipv4_link_local");
        }
    }
    None
}

/// Filters physical/Up interfaces for ICE binding and logs every excluded card.
pub fn select_ice_bind_addrs(
    interfaces: &[NetworkInterfaceInfo],
    loopback_only: bool,
) -> Vec<String> {
    if loopback_only {
        return vec!["127.0.0.1:0".to_string()];
    }

    let mut addrs = Vec::new();
    let mut logged_filtered = std::collections::HashSet::new();

    for iface in interfaces {
        if let Some(reason) = interface_filter_reason(iface) {
            let key = format!("{}:{reason}", iface.name);
            if logged_filtered.insert(key) {
                let (ip_fmt, _) = format_diagnostic_ip(&iface.ip.to_string());
                tracing::info!(
                    session_id = "ice_diag",
                    event = "ice_interface_filtered",
                    name = %iface.name,
                    ip = %ip_fmt,
                    is_up = iface.is_up,
                    reason,
                    "Filtered interface from ICE candidates"
                );
            }
            continue;
        }
        let bind = match iface.ip {
            IpAddr::V4(v4) => format!("{v4}:0"),
            IpAddr::V6(v6) => format!("[{v6}]:0"),
        };
        if !addrs.contains(&bind) {
            addrs.push(bind);
        }
    }

    if addrs.is_empty() {
        vec!["0.0.0.0:0".to_string(), "[::]:0".to_string()]
    } else {
        addrs
    }
}

fn detect_default_route_ips() -> Vec<IpAddr> {
    let mut out = Vec::new();
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                out.push(addr.ip());
            }
        }
    }
    if let Ok(sock) = UdpSocket::bind("[::]:0") {
        if sock.connect("[2001:4860:4860::8888]:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                out.push(addr.ip());
            }
        }
    }
    out
}

/// Parses Windows `ipconfig` output and combines it with active default-route socket checks.
pub fn parse_ipconfig_interfaces(
    output: &str,
    default_route_ips: &[IpAddr],
) -> Vec<NetworkInterfaceInfo> {
    let mut results = Vec::new();
    let mut current_name = String::new();
    let mut pending_ips: Vec<IpAddr> = Vec::new();
    let mut adapter_has_gw = false;
    let mut adapter_is_up = true;

    let flush_adapter = |name: &str,
                         ips: &mut Vec<IpAddr>,
                         has_gw: bool,
                         is_up: bool,
                         results: &mut Vec<NetworkInterfaceInfo>| {
        if name.is_empty() {
            ips.clear();
            return;
        }
        if ips.is_empty() {
            if !is_up {
                results.push(NetworkInterfaceInfo {
                    name: name.to_string(),
                    ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    has_default_route: false,
                    is_up: false,
                });
            }
            return;
        }
        for ip in ips.drain(..) {
            let has_default = has_gw || default_route_ips.contains(&ip);
            results.push(NetworkInterfaceInfo {
                name: name.to_string(),
                ip,
                has_default_route: has_default,
                is_up,
            });
        }
    };

    for raw_line in output.lines() {
        let trimmed = raw_line.trim_end();
        if !trimmed.is_empty() && !trimmed.starts_with(' ') && !trimmed.starts_with('\t') {
            if let Some(colon_pos) = trimmed.rfind(':') {
                flush_adapter(
                    &current_name,
                    &mut pending_ips,
                    adapter_has_gw,
                    adapter_is_up,
                    &mut results,
                );
                let header = trimmed[..colon_pos].trim();
                current_name = header
                    .strip_prefix("Ethernet adapter ")
                    .or_else(|| header.strip_prefix("Wireless LAN adapter "))
                    .or_else(|| header.strip_prefix("Unknown adapter "))
                    .unwrap_or(header)
                    .to_string();
                adapter_has_gw = false;
                adapter_is_up = true;
            }
            continue;
        }

        let line = trimmed.trim();
        if let Some((label, val)) = line.split_once(':') {
            let label_low = label.to_ascii_lowercase();
            let val_clean = val.trim().trim_end_matches("(Preferred)").trim();
            let val_no_zone = val_clean.split('%').next().unwrap_or(val_clean).trim();

            if label_low.contains("media state")
                && val_clean.to_ascii_lowercase().contains("disconnected")
            {
                adapter_is_up = false;
            } else if label_low.contains("ipv4 address") || label_low.contains("ipv6 address") {
                if let Ok(ip) = val_no_zone.parse::<IpAddr>() {
                    pending_ips.push(ip);
                }
            } else if label_low.contains("default gateway") && !val_no_zone.is_empty() {
                adapter_has_gw = true;
            }
        }
    }
    flush_adapter(
        &current_name,
        &mut pending_ips,
        adapter_has_gw,
        adapter_is_up,
        &mut results,
    );

    results
}

/// Converts locale-independent `Win32AdapterInfo` records into `NetworkInterfaceInfo` entries.
pub fn adapters_to_network_interfaces(
    adapters: &[fastdesk_core::wol::Win32AdapterInfo],
    default_route_ips: &[IpAddr],
) -> Vec<NetworkInterfaceInfo> {
    let mut results = Vec::new();
    for adapter in adapters {
        let name = if adapter.is_virtual_hint
            && !VIRTUAL_ADAPTER_KEYWORDS
                .iter()
                .any(|kw| adapter.friendly_name.to_ascii_lowercase().contains(kw))
            && !adapter.description.is_empty()
        {
            format!("{} ({})", adapter.friendly_name, adapter.description)
        } else if !adapter.friendly_name.is_empty() {
            adapter.friendly_name.clone()
        } else {
            adapter.description.clone()
        };
        if name.is_empty() {
            continue;
        }
        if adapter.ips.is_empty() {
            if !adapter.is_up {
                results.push(NetworkInterfaceInfo {
                    name,
                    ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    has_default_route: false,
                    is_up: false,
                });
            }
            continue;
        }
        for &ip in &adapter.ips {
            let has_default = adapter.has_gateway || default_route_ips.contains(&ip);
            results.push(NetworkInterfaceInfo {
                name: name.clone(),
                ip,
                has_default_route: has_default,
                is_up: adapter.is_up,
            });
        }
    }
    results
}

/// Enumerates local network interfaces (name, IP, default-route flag) via Win32
/// `GetAdaptersAddresses` (locale-independent) for startup diagnostics and ICE binding.
pub fn enumerate_network_interfaces() -> Vec<NetworkInterfaceInfo> {
    let default_ips = detect_default_route_ips();
    #[cfg(windows)]
    {
        let adapters = fastdesk_core::wol::enumerate_win32_adapters();
        let ifaces = adapters_to_network_interfaces(&adapters, &default_ips);
        if !ifaces.is_empty() {
            return ifaces;
        }
    }

    default_ips
        .into_iter()
        .map(|ip| NetworkInterfaceInfo {
            name: "default".to_string(),
            ip,
            has_default_route: true,
            is_up: true,
        })
        .collect()
}

/// Logs all local network interfaces at `info` level at application startup.
pub fn log_startup_network_interfaces(component: &str, interfaces: &[NetworkInterfaceInfo]) {
    if interfaces.is_empty() {
        tracing::info!(
            session_id = "none",
            event = "network_interface",
            component,
            name = "none",
            ip = "none",
            default_route = false,
            "No local network interfaces detected"
        );
        return;
    }
    for iface in interfaces {
        let (ip_display, _scope) = format_diagnostic_ip(&iface.ip.to_string());
        tracing::info!(
            session_id = "none",
            event = "network_interface",
            component,
            name = %iface.name,
            ip = %ip_display,
            default_route = iface.has_default_route,
            up = iface.is_up,
            "Local network interface"
        );
    }
}

/// Resolves which local interface owns `ip_str` (used for host candidates and srflx/relay related_address).
pub fn lookup_interface_for_ip(interfaces: &[NetworkInterfaceInfo], ip_str: &str) -> String {
    let cleaned = ip_str.split('%').next().unwrap_or(ip_str).trim();
    let Ok(ip) = cleaned.parse::<IpAddr>() else {
        return "unknown".to_string();
    };
    if ip.is_loopback() {
        return "loopback".to_string();
    }
    if let Some(found) = interfaces.iter().find(|i| i.ip == ip) {
        return found.name.clone();
    }
    "unknown".to_string()
}

const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;

/// Result of `--nat-probe` comparing public mapped ports from 2 distinct STUN servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NatProbeResult {
    pub server1: String,
    pub mapped1: SocketAddr,
    pub server2: String,
    pub mapped2: SocketAddr,
    pub endpoint_dependent: bool,
}

fn build_stun_binding_request(tx_id: [u8; 12]) -> [u8; 20] {
    let mut pkt = [0u8; 20];
    pkt[0..2].copy_from_slice(&0x0001u16.to_be_bytes()); // Binding Request
    pkt[2..4].copy_from_slice(&0u16.to_be_bytes()); // Message length = 0
    pkt[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    pkt[8..20].copy_from_slice(&tx_id);
    pkt
}

/// Parses a STUN Binding Success Response (0x0101), extracting `XOR-MAPPED-ADDRESS` (or `MAPPED-ADDRESS`).
pub fn parse_stun_binding_response(pkt: &[u8], expected_tx_id: &[u8; 12]) -> Option<SocketAddr> {
    if pkt.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    let msg_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    let cookie = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if msg_type != 0x0101 || cookie != STUN_MAGIC_COOKIE || &pkt[8..20] != expected_tx_id {
        return None;
    }
    let end = (20 + msg_len).min(pkt.len());
    let mut pos = 20usize;
    let mut fallback_mapped = None;

    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let attr_len = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > end {
            break;
        }
        let val = &pkt[pos..pos + attr_len];
        if attr_type == 0x0020 && val.len() >= 8 {
            // XOR-MAPPED-ADDRESS
            let family = val[1];
            let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            if family == 0x01 {
                let raw_ip =
                    u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ STUN_MAGIC_COOKIE;
                return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(raw_ip)), xport));
            } else if family == 0x02 && val.len() >= 20 {
                let mut ip_bytes = [0u8; 16];
                ip_bytes.copy_from_slice(&val[4..20]);
                for i in 0..4 {
                    ip_bytes[i] ^= pkt[4 + i];
                }
                for i in 0..12 {
                    ip_bytes[4 + i] ^= expected_tx_id[i];
                }
                return Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), xport));
            }
        } else if attr_type == 0x0001 && val.len() >= 8 {
            // MAPPED-ADDRESS
            let family = val[1];
            let port = u16::from_be_bytes([val[2], val[3]]);
            if family == 0x01 {
                fallback_mapped = Some(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(val[4], val[5], val[6], val[7])),
                    port,
                ));
            }
        }
        let padded = (attr_len + 3) & !3;
        pos += padded;
    }

    fallback_mapped
}

fn resolve_stun_host_port(stun_url: &str) -> Option<(String, SocketAddr)> {
    let trimmed = stun_url.trim();
    let host_port = trimmed.strip_prefix("stun:").unwrap_or(trimmed);
    let host_port = host_port.split('?').next().unwrap_or(host_port).trim();
    let with_port = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:3478")
    };
    let addr = with_port.to_socket_addrs().ok()?.find(|a| a.is_ipv4())?;
    Some((with_port, addr))
}

fn stun_query_once(sock: &UdpSocket, target: SocketAddr, seed: u64) -> Result<SocketAddr, String> {
    let mut tx_id = [0u8; 12];
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    tx_id[0..8].copy_from_slice(&seed.to_be_bytes());
    tx_id[8..12].copy_from_slice(&(now_ns as u32).to_be_bytes());
    let req = build_stun_binding_request(tx_id);
    let mut buf = [0u8; 512];

    for _attempt in 0..2 {
        sock.send_to(&req, target)
            .map_err(|e| format!("STUN send_to {target} failed: {e}"))?;
        if let Ok((n, _from)) = sock.recv_from(&mut buf) {
            if let Some(mapped) = parse_stun_binding_response(&buf[..n], &tx_id) {
                return Ok(mapped);
            }
        }
    }
    Err(format!("STUN Binding timed out for {target}"))
}

/// Sends STUN Binding requests from the SAME local UDP socket to 2 distinct STUN server IPs
/// and classifies endpoint-independent vs endpoint-dependent (symmetric-like) NAT mapping.
pub fn probe_nat_mapping(configured_stun_urls: &[String]) -> Result<NatProbeResult, String> {
    let mut candidates = Vec::new();
    for url in configured_stun_urls {
        if let Some(resolved) = resolve_stun_host_port(url) {
            candidates.push(resolved);
        }
    }
    for fallback in ["stun.l.google.com:19302", "stun1.l.google.com:19302"] {
        if let Some(resolved) = resolve_stun_host_port(fallback) {
            candidates.push(resolved);
        }
    }

    let first = candidates
        .first()
        .cloned()
        .ok_or_else(|| "No reachable IPv4 STUN server resolved".to_string())?;
    let second = candidates
        .iter()
        .find(|(_, addr)| addr.ip() != first.1.ip())
        .cloned()
        .ok_or_else(|| "Could not resolve 2 STUN servers with distinct IPs".to_string())?;

    let sock = UdpSocket::bind("0.0.0.0:0")
        .map_err(|e| format!("Failed to bind UDP socket for NAT probe: {e}"))?;
    sock.set_read_timeout(Some(Duration::from_millis(1500)))
        .map_err(|e| format!("Failed to set socket timeout: {e}"))?;

    let mapped1 = stun_query_once(&sock, first.1, 0xA1A2_A3A4_B1B2_B3B4)?;
    let mapped2 = stun_query_once(&sock, second.1, 0xC1C2_C3C4_D1D2_D3D4)?;
    let endpoint_dependent = mapped1.port() != mapped2.port();

    let (ip1, _) = format_diagnostic_ip(&mapped1.ip().to_string());
    let (ip2, _) = format_diagnostic_ip(&mapped2.ip().to_string());
    let classification = if endpoint_dependent {
        "NAT: endpoint-dependent (symmetric-like)"
    } else {
        "NAT: endpoint-independent mapping"
    };

    tracing::info!(
        session_id = "ice_diag",
        event = "nat_probe_result",
        stun1 = %first.0,
        mapped1 = %format!("{ip1}:{}", mapped1.port()),
        stun2 = %second.0,
        mapped2 = %format!("{ip2}:{}", mapped2.port()),
        classification,
        "{classification}"
    );
    println!("STUN1 ({}) -> {ip1}:{}", first.0, mapped1.port());
    println!("STUN2 ({}) -> {ip2}:{}", second.0, mapped2.port());
    println!("{classification}");

    Ok(NatProbeResult {
        server1: first.0,
        mapped1,
        server2: second.0,
        mapped2,
        endpoint_dependent,
    })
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

    #[test]
    fn redacts_public_ips_and_preserves_local_ips() {
        assert_eq!(
            format_diagnostic_ip("1.54.123.45"),
            ("1.54.x.x".to_string(), "public")
        );
        assert_eq!(
            format_diagnostic_ip("192.168.1.42"),
            ("192.168.1.42".to_string(), "local")
        );
        assert_eq!(
            format_diagnostic_ip("127.0.0.1"),
            ("127.0.0.1".to_string(), "local")
        );
        assert_eq!(
            format_diagnostic_ip("2001:4860:4860::8888"),
            ("2001:4860::x:x".to_string(), "public")
        );
    }

    #[test]
    fn parses_ipconfig_adapters_and_default_route() {
        let sample = "\r\nWireless LAN adapter Wi-Fi:\r\n\r\n   IPv4 Address. . . . . . . . . . . : 192.168.1.10(Preferred)\r\n   IPv6 Address. . . . . . . . . . . : 2402:800:6105::10(Preferred)\r\n   Link-local IPv6 Address . . . . . : fe80::1%12(Preferred)\r\n   Default Gateway . . . . . . . . . : 192.168.1.1\r\n\r\nEthernet adapter vEthernet (WSL):\r\n\r\n   IPv4 Address. . . . . . . . . . . : 172.25.0.1(Preferred)\r\n   Default Gateway . . . . . . . . . :\r\n\r\nEthernet adapter Ethernet 2:\r\n\r\n   Media State . . . . . . . . . . . : Media disconnected\r\n";
        let ifaces = parse_ipconfig_interfaces(sample, &[]);
        assert_eq!(ifaces.len(), 5);
        assert_eq!(ifaces[0].name, "Wi-Fi");
        assert!(ifaces[0].has_default_route);
        assert!(ifaces[0].is_up);
        assert_eq!(lookup_interface_for_ip(&ifaces, "192.168.1.10"), "Wi-Fi");

        let binds = select_ice_bind_addrs(&ifaces, false);
        assert!(binds.contains(&"192.168.1.10:0".to_string()));
        assert!(binds.contains(&"[2402:800:6105::10]:0".to_string()));
        assert!(!binds.iter().any(|b| b.contains("172.25.0.1")));
        assert!(!binds.iter().any(|b| b.contains("fe80")));
    }

    #[test]
    fn parses_stun_xor_mapped_address_response() {
        let tx_id = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let mut pkt = vec![0u8; 32];
        pkt[0..2].copy_from_slice(&0x0101u16.to_be_bytes());
        pkt[2..4].copy_from_slice(&12u16.to_be_bytes());
        pkt[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        pkt[8..20].copy_from_slice(&tx_id);
        // XOR-MAPPED-ADDRESS (0x0020), len 8
        pkt[20..22].copy_from_slice(&0x0020u16.to_be_bytes());
        pkt[22..24].copy_from_slice(&8u16.to_be_bytes());
        pkt[24] = 0;
        pkt[25] = 0x01; // IPv4
        let xport = 54321u16 ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
        pkt[26..28].copy_from_slice(&xport.to_be_bytes());
        let xip = u32::from(Ipv4Addr::new(1, 54, 12, 34)) ^ STUN_MAGIC_COOKIE;
        pkt[28..32].copy_from_slice(&xip.to_be_bytes());

        let parsed = parse_stun_binding_response(&pkt, &tx_id).expect("valid STUN response");
        assert_eq!(
            parsed,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 54, 12, 34)), 54321)
        );
    }

    #[test]
    fn converts_win32_adapters_and_filters_virtual_descriptions() {
        let adapters = vec![
            fastdesk_core::wol::Win32AdapterInfo {
                friendly_name: "Wi-Fi".into(),
                description: "Intel(R) Wi-Fi".into(),
                mac: Some("A4:5E:60:C1:D2:E3".into()),
                ips: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))],
                has_gateway: true,
                is_up: true,
                is_virtual_hint: false,
            },
            fastdesk_core::wol::Win32AdapterInfo {
                friendly_name: "Ethernet 5".into(),
                description: "Hyper-V Virtual Ethernet Adapter".into(),
                mac: Some("00:15:5D:AA:BB:CC".into()),
                ips: vec![IpAddr::V4(Ipv4Addr::new(172, 25, 0, 1))],
                has_gateway: false,
                is_up: true,
                is_virtual_hint: true,
            },
        ];
        let ifaces = adapters_to_network_interfaces(&adapters, &[]);
        let binds = select_ice_bind_addrs(&ifaces, false);
        assert_eq!(binds, vec!["192.168.1.10:0".to_string()]);
    }
}
