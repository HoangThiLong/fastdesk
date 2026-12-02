use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use crate::CoreError;

const VIRTUAL_NIC_KEYWORDS: &[&str] = &[
    "vethernet",
    "vmware",
    "vmnet",
    "virtualbox",
    "hyper-v",
    "wsl",
    "docker",
    "loopback",
    "bluetooth",
    "teredo",
    "isatap",
    "tap-windows",
    "wintun",
    "wireguard",
    "zerotier",
    "radmin",
];

/// Locale-independent network adapter metadata retrieved from Win32 `GetAdaptersAddresses`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Win32AdapterInfo {
    pub friendly_name: String,
    pub description: String,
    pub mac: Option<String>,
    pub ips: Vec<IpAddr>,
    pub has_gateway: bool,
    pub is_up: bool,
    pub is_virtual_hint: bool,
}

#[cfg(windows)]
unsafe fn pwstr_to_string(ptr: windows::core::PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < 512 && *ptr.0.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr.0, len))
}

/// Enumerates local Windows network adapters using `GetAdaptersAddresses` (locale-independent).
#[cfg(windows)]
pub fn enumerate_win32_adapters() -> Vec<Win32AdapterInfo> {
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_INCLUDE_PREFIX,
        IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };

    const IF_TYPE_TUNNEL: u32 = 131;

    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_INCLUDE_PREFIX;
    let mut size: u32 = 16 * 1024;
    let mut aligned_buf: Vec<u64> = Vec::new();
    let mut got_ok = false;

    for _ in 0..4 {
        aligned_buf.resize((size as usize).div_ceil(8), 0);
        let rc = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC.0),
                flags,
                None,
                Some(aligned_buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
                &mut size,
            )
        };
        if rc == NO_ERROR.0 {
            got_ok = true;
            break;
        }
        if rc != ERROR_BUFFER_OVERFLOW.0 {
            return Vec::new();
        }
    }

    if !got_ok || aligned_buf.is_empty() {
        return Vec::new();
    }

    let mut adapters = Vec::new();
    let mut cur = aligned_buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !cur.is_null() {
        let a = unsafe { &*cur };
        let friendly_name = unsafe { pwstr_to_string(a.FriendlyName) };
        let description = unsafe { pwstr_to_string(a.Description) };
        let is_up = a.OperStatus == IfOperStatusUp;
        let has_gateway = !a.FirstGatewayAddress.is_null();

        let mac = if a.PhysicalAddressLength == 6 {
            let mut raw = [0u8; 6];
            raw.copy_from_slice(&a.PhysicalAddress[..6]);
            if raw == [0u8; 6] {
                None
            } else {
                Some(format_mac_address(&raw))
            }
        } else {
            None
        };

        let mut ips = Vec::new();
        let mut ua = a.FirstUnicastAddress;
        while !ua.is_null() {
            let ua_ref = unsafe { &*ua };
            let sa = ua_ref.Address.lpSockaddr;
            if !sa.is_null() {
                let family = unsafe { (*sa).sa_family };
                if family == AF_INET {
                    let sin = unsafe { &*(sa.cast::<SOCKADDR_IN>()) };
                    let b = unsafe { sin.sin_addr.S_un.S_un_b };
                    ips.push(IpAddr::V4(Ipv4Addr::new(b.s_b1, b.s_b2, b.s_b3, b.s_b4)));
                } else if family == AF_INET6 {
                    let sin6 = unsafe { &*(sa.cast::<SOCKADDR_IN6>()) };
                    let bytes = unsafe { sin6.sin6_addr.u.Byte };
                    ips.push(IpAddr::V6(Ipv6Addr::from(bytes)));
                }
            }
            ua = ua_ref.Next;
        }

        let low_name = friendly_name.to_ascii_lowercase();
        let low_desc = description.to_ascii_lowercase();
        let is_virtual_hint = a.IfType == IF_TYPE_SOFTWARE_LOOPBACK
            || a.IfType == IF_TYPE_TUNNEL
            || VIRTUAL_NIC_KEYWORDS
                .iter()
                .any(|kw| low_name.contains(kw) || low_desc.contains(kw));

        adapters.push(Win32AdapterInfo {
            friendly_name,
            description,
            mac,
            ips,
            has_gateway,
            is_up,
            is_virtual_hint,
        });

        cur = a.Next;
    }

    adapters
}

#[cfg(not(windows))]
pub fn enumerate_win32_adapters() -> Vec<Win32AdapterInfo> {
    Vec::new()
}

/// Selects the primary physical NIC MAC address from `Win32AdapterInfo` records.
pub fn select_primary_mac_from_adapters(
    adapters: &[Win32AdapterInfo],
    preferred_ips: &[IpAddr],
) -> Option<String> {
    let is_physical = |a: &&Win32AdapterInfo| a.is_up && a.mac.is_some() && !a.is_virtual_hint;

    if let Some(best) = adapters
        .iter()
        .find(|a| is_physical(a) && a.ips.iter().any(|ip| preferred_ips.contains(ip)))
    {
        return best.mac.clone();
    }
    if let Some(with_gw) = adapters.iter().find(|a| is_physical(a) && a.has_gateway) {
        return with_gw.mac.clone();
    }
    adapters
        .iter()
        .find(is_physical)
        .and_then(|a| a.mac.clone())
}

/// Parses a MAC address from `"AA:BB:CC:DD:EE:FF"`, `"AA-BB-CC-DD-EE-FF"`, or `"AABBCCDDEEFF"`.
pub fn parse_mac_address(raw: &str) -> Result<[u8; 6], CoreError> {
    let hex_only: String = raw
        .trim()
        .chars()
        .filter(|&c| c != ':' && c != '-' && c != '.')
        .collect();
    if hex_only.len() != 12 || !hex_only.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(CoreError::Config(format!("invalid MAC address '{raw}'")));
    }
    let decoded = hex::decode(&hex_only)
        .map_err(|e| CoreError::Config(format!("invalid MAC hex '{raw}': {e}")))?;
    let mac: [u8; 6] = decoded
        .try_into()
        .map_err(|_| CoreError::Config(format!("invalid MAC length '{raw}'")))?;
    if mac == [0u8; 6] {
        return Err(CoreError::Config("zero MAC address is not valid".into()));
    }
    Ok(mac)
}

/// Formats a 6-byte MAC address as uppercase colon-separated hex (`"AA:BB:CC:DD:EE:FF"`).
pub fn format_mac_address(mac: &[u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

/// Builds the 102-byte IEEE Wake-on-LAN magic packet (`6 x 0xFF` + `16 x MAC`).
pub fn build_magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut pkt = [0u8; 102];
    pkt[..6].fill(0xFF);
    for i in 0..16 {
        let start = 6 + i * 6;
        pkt[start..start + 6].copy_from_slice(&mac);
    }
    pkt
}

/// Sends a Wake-on-LAN magic packet directly to `target` (used by unit tests and custom targets).
pub fn send_wol_magic_packet_to(mac_str: &str, target: SocketAddr) -> Result<(), CoreError> {
    let mac = parse_mac_address(mac_str)?;
    let packet = build_magic_packet(mac);
    let sock = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0)))
        .map_err(|e| CoreError::Config(format!("WoL UDP bind failed: {e}")))?;
    sock.set_broadcast(true)
        .map_err(|e| CoreError::Config(format!("WoL set_broadcast failed: {e}")))?;
    sock.send_to(&packet, target)
        .map_err(|e| CoreError::Config(format!("WoL send_to failed: {e}")))?;
    Ok(())
}

/// Broadcasts a Wake-on-LAN magic packet (`6x FF + 16x MAC`) over UDP ports 9 and 7
/// on both `255.255.255.255` and the active local `/24` subnet broadcast (best effort).
pub fn send_wol_magic_packet(mac_str: &str) -> Result<(), CoreError> {
    let mac = parse_mac_address(mac_str)?;
    let packet = build_magic_packet(mac);
    let sock = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0)))
        .map_err(|e| CoreError::Config(format!("WoL UDP bind failed: {e}")))?;
    sock.set_broadcast(true)
        .map_err(|e| CoreError::Config(format!("WoL set_broadcast failed: {e}")))?;

    let mut targets = vec![
        SocketAddr::from((Ipv4Addr::BROADCAST, 9)),
        SocketAddr::from((Ipv4Addr::BROADCAST, 7)),
    ];

    if let Some(IpAddr::V4(local_v4)) = detect_default_route_ipv4() {
        let o = local_v4.octets();
        if !local_v4.is_loopback() {
            targets.push(SocketAddr::from((Ipv4Addr::new(o[0], o[1], o[2], 255), 9)));
        }
    }

    let mut sent_any = false;
    let mut last_err = None;
    for target in targets {
        match sock.send_to(&packet, target) {
            Ok(_) => sent_any = true,
            Err(err) => last_err = Some(err),
        }
    }

    if sent_any {
        tracing::info!(
            session_id = "wol",
            event = "wol_magic_packet_sent",
            mac = %format_mac_address(&mac),
            "Sent Wake-on-LAN magic packet"
        );
        Ok(())
    } else {
        Err(CoreError::Config(format!(
            "WoL broadcast failed: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown socket error".into())
        )))
    }
}

fn detect_default_route_ipv4() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    sock.local_addr().ok().map(|a| a.ip())
}

/// Extracts the primary physical NIC MAC address (`"AA:BB:CC:DD:EE:FF"`) from `ipconfig /all` output.
pub fn parse_primary_mac_from_ipconfig_all(
    output: &str,
    preferred_ips: &[IpAddr],
) -> Option<String> {
    #[derive(Default)]
    struct Adapter {
        name: String,
        mac: Option<String>,
        ips: Vec<IpAddr>,
        has_gateway: bool,
        is_up: bool,
    }

    let mut adapters: Vec<Adapter> = Vec::new();
    let mut cur = Adapter {
        is_up: true,
        ..Default::default()
    };

    let flush = |cur: &mut Adapter, out: &mut Vec<Adapter>| {
        if !cur.name.is_empty() {
            out.push(std::mem::take(cur));
            cur.is_up = true;
        }
    };

    for raw_line in output.lines() {
        let trimmed = raw_line.trim_end();
        if !trimmed.is_empty() && !trimmed.starts_with(' ') && !trimmed.starts_with('\t') {
            if let Some(colon) = trimmed.rfind(':') {
                flush(&mut cur, &mut adapters);
                cur.name = trimmed[..colon].trim().to_string();
                cur.is_up = true;
            }
            continue;
        }

        let line = trimmed.trim();
        let Some((label, val)) = line.split_once(':') else {
            continue;
        };
        let label_low = label.to_ascii_lowercase();
        let val_clean = val.trim().trim_end_matches("(Preferred)").trim();
        let val_no_zone = val_clean.split('%').next().unwrap_or(val_clean).trim();

        if label_low.contains("media state")
            && val_clean.to_ascii_lowercase().contains("disconnected")
        {
            cur.is_up = false;
        } else if label_low.contains("physical address") {
            if let Ok(mac) = parse_mac_address(val_clean) {
                cur.mac = Some(format_mac_address(&mac));
            }
        } else if label_low.contains("ipv4 address") || label_low.contains("ipv6 address") {
            if let Ok(ip) = val_no_zone.parse::<IpAddr>() {
                cur.ips.push(ip);
            }
        } else if label_low.contains("default gateway") && !val_no_zone.is_empty() {
            cur.has_gateway = true;
        }
    }
    flush(&mut cur, &mut adapters);

    let is_physical = |a: &Adapter| -> bool {
        let low = a.name.to_ascii_lowercase();
        a.is_up && a.mac.is_some() && !VIRTUAL_NIC_KEYWORDS.iter().any(|kw| low.contains(kw))
    };

    if let Some(best) = adapters
        .iter()
        .find(|a| is_physical(a) && a.ips.iter().any(|ip| preferred_ips.contains(ip)))
    {
        return best.mac.clone();
    }
    if let Some(with_gw) = adapters.iter().find(|a| is_physical(a) && a.has_gateway) {
        return with_gw.mac.clone();
    }
    adapters.into_iter().find(is_physical).and_then(|a| a.mac)
}

/// Detects this machine's primary physical MAC address (`"AA:BB:CC:DD:EE:FF"`) via Win32
/// `GetAdaptersAddresses` (locale-independent, no subprocess window).
pub fn detect_primary_mac_address() -> Option<String> {
    #[cfg(windows)]
    {
        let adapters = enumerate_win32_adapters();
        let preferred: Vec<IpAddr> = detect_default_route_ipv4().into_iter().collect();
        select_primary_mac_from_adapters(&adapters, &preferred)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_mac_addresses() {
        let mac = parse_mac_address("aa-bb-cc-11-22-33").expect("valid mac");
        assert_eq!(mac, [0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]);
        assert_eq!(format_mac_address(&mac), "AA:BB:CC:11:22:33");
        assert_eq!(
            parse_mac_address("AA:BB:CC:11:22:33").unwrap(),
            [0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]
        );
        assert_eq!(
            parse_mac_address("aabbcc112233").unwrap(),
            [0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]
        );
        assert!(parse_mac_address("00:00:00:00:00:00").is_err());
        assert!(parse_mac_address("invalid").is_err());
    }

    #[test]
    fn builds_102_byte_magic_packet() {
        let mac = [0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x23];
        let pkt = build_magic_packet(mac);
        assert_eq!(pkt.len(), 102);
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        for chunk in pkt[6..].chunks_exact(6) {
            assert_eq!(chunk, &mac);
        }
    }

    #[test]
    fn parses_primary_mac_excluding_virtual_adapters() {
        let sample = "\
Ethernet adapter vEthernet (WSL):
   Physical Address. . . . . . . . . : 00-15-5D-AA-BB-CC
   IPv4 Address. . . . . . . . . . . : 172.20.0.1(Preferred)

Ethernet adapter Ethernet:
   Media State . . . . . . . . . . . : Media disconnected
   Physical Address. . . . . . . . . : 10-20-30-40-50-60

Wireless LAN adapter Wi-Fi:
   Physical Address. . . . . . . . . : A4-5E-60-C1-D2-E3
   IPv4 Address. . . . . . . . . . . : 192.168.1.55(Preferred)
   Default Gateway . . . . . . . . . : 192.168.1.1
";
        let preferred = [IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55))];
        assert_eq!(
            parse_primary_mac_from_ipconfig_all(sample, &preferred),
            Some("A4:5E:60:C1:D2:E3".to_string())
        );
    }

    #[test]
    fn sends_wol_magic_packet_over_udp() {
        let rx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind receiver");
        rx_sock
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .expect("timeout");
        let target = rx_sock.local_addr().expect("addr");

        send_wol_magic_packet_to("12:34:56:78:9A:BC", target).expect("send magic packet");

        let mut buf = [0u8; 256];
        let (n, _) = rx_sock.recv_from(&mut buf).expect("recv magic packet");
        assert_eq!(n, 102);
        assert_eq!(&buf[..6], &[0xFF; 6]);
        assert_eq!(&buf[6..12], &[0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC]);
    }

    #[test]
    fn selects_primary_mac_from_win32_adapters_excluding_virtual() {
        let adapters = vec![
            Win32AdapterInfo {
                friendly_name: "Ethernet 4".into(),
                description: "Hyper-V Virtual Ethernet Adapter".into(),
                mac: Some("00:15:5D:AA:BB:CC".into()),
                ips: vec![IpAddr::V4(Ipv4Addr::new(172, 20, 0, 1))],
                has_gateway: false,
                is_up: true,
                is_virtual_hint: true,
            },
            Win32AdapterInfo {
                friendly_name: "Ethernet".into(),
                description: "Realtek Gaming GbE Family Controller".into(),
                mac: Some("10:20:30:40:50:60".into()),
                ips: vec![],
                has_gateway: false,
                is_up: false,
                is_virtual_hint: false,
            },
            Win32AdapterInfo {
                friendly_name: "WLAN".into(),
                description: "Intel(R) Wi-Fi 6E AX211".into(),
                mac: Some("A4:5E:60:C1:D2:E3".into()),
                ips: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55))],
                has_gateway: true,
                is_up: true,
                is_virtual_hint: false,
            },
        ];
        let preferred = [IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55))];
        assert_eq!(
            select_primary_mac_from_adapters(&adapters, &preferred),
            Some("A4:5E:60:C1:D2:E3".to_string())
        );

        #[cfg(windows)]
        {
            let enumerated = enumerate_win32_adapters();
            assert!(!enumerated.is_empty());
        }
    }
}
