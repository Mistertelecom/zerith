use super::*;

pub(super) fn port_service_label(port: u16) -> &'static str {
    match port {
        22 => "SSH",
        23 => "Telnet",
        53 => "DNS",
        80 => "HTTP",
        161 => "SNMP",
        179 => "BGP",
        443 => "HTTPS",
        830 => "NETCONF/SSH",
        3389 => "RDP",
        8006 => "Proxmox-VE",
        8080 => "HTTP-Alt",
        8291 => "Winbox",
        8443 => "HTTPS",
        8728 => "MikroTik-API",
        8729 => "MikroTik-API-SSL",
        _ => "TCP",
    }
}

/// Expands an IPv4 CIDR (`10.0.0.0/28`) or last-octet range (`10.0.0.1-20`)
/// into up to `max_hosts` IP strings.
pub fn expand_subnet_or_range(raw: &str, max_hosts: usize) -> Vec<String> {
    let trimmed = raw.trim();
    if let Some((ip_part, prefix_part)) = trimmed.split_once('/') {
        let Ok(ipv4) = ip_part.trim().parse::<std::net::Ipv4Addr>() else {
            return vec![trimmed.to_string()];
        };
        let Ok(prefix) = prefix_part.trim().parse::<u32>() else {
            return vec![trimmed.to_string()];
        };
        if prefix >= 32 {
            return vec![ipv4.to_string()];
        }
        let clamped_prefix = prefix.clamp(24, 31);
        let mask = if clamped_prefix == 0 {
            0
        } else {
            !0u32 << (32 - clamped_prefix)
        };
        let base = u32::from(ipv4) & mask;
        let count = 1u32 << (32 - clamped_prefix);
        let (start_off, end_off) = if clamped_prefix <= 30 && count > 2 {
            (1, count - 1)
        } else {
            (0, count)
        };
        return (start_off..end_off)
            .take(max_hosts)
            .map(|off| std::net::Ipv4Addr::from(base + off).to_string())
            .collect();
    }
    if let Some((prefix_dots, range_part)) = trimmed.rsplit_once('.') {
        if let Some((start_s, end_s)) = range_part.split_once('-') {
            if let (Ok(s), Ok(e)) = (start_s.trim().parse::<u8>(), end_s.trim().parse::<u8>()) {
                if s <= e {
                    return (s..=e)
                        .take(max_hosts)
                        .map(|last| format!("{prefix_dots}.{last}"))
                        .collect();
                }
            }
        }
    }
    vec![trimmed.to_string()]
}

#[derive(Debug, Clone)]
pub struct ProbeRow {
    pub host: String,
    pub resolved_ip: String,
    pub port: u16,
    pub service: &'static str,
    pub open: bool,
    pub rtt_ms: Option<f64>,
    pub detail: String,
}

pub fn fingerprint_probed_host(
    host_rows: &[ProbeRow],
) -> Option<(Vendor, DeviceRole, DeviceTransport, u16, Vec<String>)> {
    let open_rows: Vec<&ProbeRow> = host_rows.iter().filter(|r| r.open).collect();
    if open_rows.is_empty() {
        return None;
    }
    let has_port = |p: u16| open_rows.iter().any(|r| r.port == p);
    let banners = open_rows
        .iter()
        .map(|r| r.detail.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");

    if has_port(8006) || banners.contains("proxmox") || banners.contains("pve-api") {
        return Some((
            Vendor::Proxmox,
            DeviceRole::Server,
            DeviceTransport::Ssh,
            if has_port(22) { 22 } else { 8006 },
            vec!["proxmox".into(), "auto-discovered".into()],
        ));
    }
    if has_port(8291)
        || has_port(8728)
        || has_port(8729)
        || banners.contains("rosssh")
        || banners.contains("mikrotik")
    {
        let transport = if has_port(22) {
            DeviceTransport::Ssh
        } else if has_port(23) {
            DeviceTransport::Telnet
        } else {
            DeviceTransport::Ssh
        };
        let port = if transport == DeviceTransport::Telnet {
            23
        } else {
            22
        };
        return Some((
            Vendor::MikrotikRouterOs,
            DeviceRole::Border,
            transport,
            port,
            vec!["mikrotik".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("smartax") || banners.contains("ma5600") || banners.contains("ma5800") {
        return Some((
            Vendor::HuaweiOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["huawei_olt".into(), "olt".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("zxa10") || banners.contains("zte") {
        return Some((
            Vendor::ZteOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["zte_olt".into(), "olt".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("fiberhome") || banners.contains("an5516") || banners.contains("an6000") {
        return Some((
            Vendor::FiberHomeOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec![
                "fiberhome_olt".into(),
                "olt".into(),
                "auto-discovered".into(),
            ],
        ));
    }
    if banners.contains("parks") || banners.contains("fiberlink") {
        return Some((
            Vendor::ParksOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["parks_olt".into(), "olt".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("vsol") || banners.contains("v1600") {
        return Some((
            Vendor::VsolOlt,
            DeviceRole::Access,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["vsol_olt".into(), "olt".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("datacom") || banners.contains("dmos") || banners.contains("dmswitch") {
        return Some((
            Vendor::Datacom,
            DeviceRole::Distribution,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["datacom".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("vyos") {
        return Some((
            Vendor::VyOS,
            DeviceRole::Border,
            DeviceTransport::Ssh,
            22,
            vec!["vyos".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("arista") {
        return Some((
            Vendor::AristaEos,
            DeviceRole::Core,
            DeviceTransport::Ssh,
            22,
            vec!["arista".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("huawei") || banners.contains("vrp") {
        return Some((
            Vendor::HuaweiVrp,
            DeviceRole::Core,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["huawei".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("junos") || banners.contains("juniper") {
        return Some((
            Vendor::JuniperJunos,
            DeviceRole::Core,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["juniper".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("ios-xe") || banners.contains("ios xe") || banners.contains("asr100") {
        return Some((
            Vendor::CiscoIosXe,
            DeviceRole::Core,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["cisco_iosxe".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("cisco") {
        return Some((
            Vendor::CiscoIos,
            DeviceRole::Core,
            if has_port(22) {
                DeviceTransport::Ssh
            } else {
                DeviceTransport::Telnet
            },
            if has_port(22) { 22 } else { 23 },
            vec!["cisco".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("fortissh")
        || banners.contains("fortinet")
        || banners.contains("fortigate")
        || banners.contains("fortios")
    {
        return Some((
            Vendor::FortinetFortiOs,
            DeviceRole::Firewall,
            DeviceTransport::Ssh,
            22,
            vec!["fortigate".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("unifi") || banners.contains("uisp") {
        return Some((
            Vendor::UbiquitiUnifi,
            DeviceRole::Access,
            DeviceTransport::Ssh,
            22,
            vec!["ubiquiti_unifi".into(), "auto-discovered".into()],
        ));
    }
    if banners.contains("airos")
        || banners.contains("airmax")
        || banners.contains("airfiber")
        || banners.contains("ubnt")
        || banners.contains("ubiquiti")
    {
        return Some((
            Vendor::UbiquitiAirOs,
            DeviceRole::Access,
            DeviceTransport::Ssh,
            22,
            vec![
                "ubiquiti_airos".into(),
                "rf".into(),
                "auto-discovered".into(),
            ],
        ));
    }
    if has_port(22) {
        return Some((
            Vendor::Linux,
            DeviceRole::Server,
            DeviceTransport::Ssh,
            22,
            vec!["linux".into(), "auto-discovered".into()],
        ));
    }
    if has_port(23) {
        return Some((
            Vendor::Generic,
            DeviceRole::Access,
            DeviceTransport::Telnet,
            23,
            vec!["telnet".into(), "auto-discovered".into()],
        ));
    }
    Some((
        Vendor::Generic,
        DeviceRole::Server,
        DeviceTransport::Ssh,
        open_rows[0].port,
        vec!["auto-discovered".into()],
    ))
}

pub(super) fn sanitize_banner_text(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .chars()
        .map(|c| if c.is_control() || c == '|' { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn probe_http_banner(stream: &mut std::net::TcpStream, host: &str) -> String {
    use std::io::{Read, Write};
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let req = format!("HEAD / HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return String::new();
    }
    let mut buf = [0u8; 512];
    let Ok(n) = stream.read(&mut buf) else {
        return String::new();
    };
    if n == 0 {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf[..n]);
    let mut parts = Vec::new();
    for line in text.lines() {
        let low = line.to_ascii_lowercase();
        if low.starts_with("server:")
            || low.starts_with("www-authenticate:")
            || low.starts_with("location:")
        {
            parts.push(sanitize_banner_text(line.trim().as_bytes()));
            if parts.len() >= 2 {
                break;
            }
        }
    }
    if parts.is_empty() {
        if let Some(first) = text.lines().next() {
            return sanitize_banner_text(first.trim().as_bytes());
        }
    }
    parts.join("; ")
}

pub(super) fn extract_der_oid_strings(cert_bytes: &[u8], oid_suffix: u8) -> Vec<String> {
    let needle = [0x06, 0x03, 0x55, 0x04, oid_suffix];
    let mut found = Vec::new();
    let mut i = 0;
    while i + needle.len() + 2 <= cert_bytes.len() {
        if cert_bytes[i..].starts_with(&needle) {
            let tag_idx = i + needle.len();
            let tag = cert_bytes[tag_idx];
            if matches!(tag, 0x0c | 0x13 | 0x16 | 0x14) {
                let len = cert_bytes[tag_idx + 1] as usize;
                let val_start = tag_idx + 2;
                if len > 0 && len < 128 && val_start + len <= cert_bytes.len() {
                    let s = sanitize_banner_text(&cert_bytes[val_start..val_start + len]);
                    if !s.is_empty() {
                        found.push(s);
                    }
                    i = val_start + len;
                    continue;
                }
            }
        }
        i += 1;
    }
    found
}

pub(super) fn build_tls12_client_hello(host: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(128);
    // ClientHello version TLS 1.2
    body.extend_from_slice(&[0x03, 0x03]);
    // 32-byte random
    body.extend_from_slice(&[0x5a; 32]);
    // Session ID len = 0
    body.push(0x00);
    // Cipher suites (5 suites = 10 bytes)
    body.extend_from_slice(&[
        0x00, 0x0a, 0xc0, 0x2f, 0xc0, 0x2b, 0x00, 0x9c, 0x00, 0x2f, 0x00, 0x35,
    ]);
    // Compression methods: 1 (null)
    body.extend_from_slice(&[0x01, 0x00]);

    let mut exts = Vec::new();
    let host_bytes = host.as_bytes();
    if host.parse::<std::net::IpAddr>().is_err()
        && !host_bytes.is_empty()
        && host_bytes.len() <= 240
    {
        let name_len = host_bytes.len() as u16;
        let list_len = name_len + 3;
        let ext_len = list_len + 2;
        exts.extend_from_slice(&[0x00, 0x00]); // server_name
        exts.extend_from_slice(&ext_len.to_be_bytes());
        exts.extend_from_slice(&list_len.to_be_bytes());
        exts.push(0x00); // host_name
        exts.extend_from_slice(&name_len.to_be_bytes());
        exts.extend_from_slice(host_bytes);
    }
    // supported_groups (secp256r1, secp384r1)
    exts.extend_from_slice(&[0x00, 0x0a, 0x00, 0x06, 0x00, 0x04, 0x00, 0x17, 0x00, 0x18]);
    // ec_point_formats (uncompressed)
    exts.extend_from_slice(&[0x00, 0x0b, 0x00, 0x02, 0x01, 0x00]);

    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);

    // Handshake header: ClientHello (0x01) + 3-byte len
    let hs_len = body.len();
    let mut hs = Vec::with_capacity(hs_len + 9);
    hs.push(0x16); // Handshake record
    hs.extend_from_slice(&[0x03, 0x01]);
    hs.extend_from_slice(&((hs_len + 4) as u16).to_be_bytes());
    hs.push(0x01); // ClientHello
    hs.push(((hs_len >> 16) & 0xff) as u8);
    hs.push(((hs_len >> 8) & 0xff) as u8);
    hs.push((hs_len & 0xff) as u8);
    hs.extend_from_slice(&body);
    hs
}

pub(super) fn probe_tls_subject(stream: &mut std::net::TcpStream, host: &str) -> String {
    use std::io::{Read, Write};
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(350)));
    let hello = build_tls12_client_hello(host);
    if stream.write_all(&hello).is_err() {
        return String::new();
    }
    let mut data = Vec::with_capacity(4096);
    let mut buf = [0u8; 2048];
    while data.len() < 8192 {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                if data.windows(5).any(|w| w == [0x06, 0x03, 0x55, 0x04, 0x03])
                    && data.len() >= 1024
                {
                    break;
                }
            }
        }
    }
    if data.is_empty() {
        return String::new();
    }
    let cns = extract_der_oid_strings(&data, 0x03);
    let orgs = extract_der_oid_strings(&data, 0x0a);
    let mut parts = Vec::new();
    if let Some(cn) = cns.last() {
        parts.push(format!("TLS CN={cn}"));
    }
    if let Some(org) = orgs.last() {
        parts.push(format!("O={org}"));
    }
    parts.join(" ")
}

pub(super) fn probe_snmp_udp(
    ip: std::net::IpAddr,
    timeout: Duration,
) -> (bool, Option<f64>, String) {
    use std::net::{SocketAddr, UdpSocket};
    use std::time::Instant;

    const SNMP_GET_SYSDESCR: &[u8] = &[
        0x30, 0x26, // SEQUENCE
        0x02, 0x01, 0x01, // version: v2c (1)
        0x04, 0x06, b'p', b'u', b'b', b'l', b'i', b'c', // community: public
        0xa0, 0x19, // GetRequest-PDU
        0x02, 0x01, 0x01, // request-id: 1
        0x02, 0x01, 0x00, // error-status: 0
        0x02, 0x01, 0x00, // error-index: 0
        0x30, 0x0e, // VarBindList
        0x30, 0x0c, // VarBind
        0x06, 0x08, 0x2b, 0x06, 0x01, 0x02, 0x01, 0x01, 0x01, 0x00, // 1.3.6.1.2.1.1.1.0
        0x05, 0x00, // NULL
    ];
    let bind_addr = if ip.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let Ok(sock) = UdpSocket::bind(bind_addr) else {
        return (false, None, "udp_bind_err".into());
    };
    let _ = sock.set_read_timeout(Some(timeout.min(Duration::from_millis(600))));
    let started = Instant::now();
    if sock
        .send_to(SNMP_GET_SYSDESCR, SocketAddr::new(ip, 161))
        .is_err()
    {
        return (false, None, "send_err".into());
    }
    let mut buf = [0u8; 1024];
    match sock.recv(&mut buf) {
        Ok(n) if n > 0 && buf[0] == 0x30 => {
            let rtt = started.elapsed().as_secs_f64() * 1000.0;
            let oid = [0x06, 0x08, 0x2b, 0x06, 0x01, 0x02, 0x01, 0x01, 0x01, 0x00];
            let detail = if let Some(pos) = buf[..n].windows(oid.len()).position(|w| w == oid) {
                let val_idx = pos + oid.len();
                if val_idx + 2 <= n && buf[val_idx] == 0x04 {
                    let (len, start) = if buf[val_idx + 1] < 0x80 {
                        (buf[val_idx + 1] as usize, val_idx + 2)
                    } else if buf[val_idx + 1] == 0x81 && val_idx + 3 <= n {
                        (buf[val_idx + 2] as usize, val_idx + 3)
                    } else {
                        (0, n)
                    };
                    if start + len <= n && len > 0 {
                        format!(
                            "SNMPv2c: {}",
                            sanitize_banner_text(&buf[start..start + len])
                        )
                    } else {
                        "SNMPv2c respondeu (public)".into()
                    }
                } else {
                    "SNMPv2c respondeu (public)".into()
                }
            } else {
                "SNMPv2c respondeu (public)".into()
            };
            (true, Some(rtt), detail)
        }
        Ok(_) => (false, None, "resposta SNMP inválida".into()),
        Err(e) => (false, None, format!("UDP/161 {}", e.kind())),
    }
}

pub(super) fn is_server_banner_port(port: u16) -> bool {
    matches!(port, 21 | 22 | 23 | 25 | 110 | 143 | 587 | 830 | 2222)
}

pub(super) fn is_http_probe_port(port: u16) -> bool {
    matches!(port, 80 | 8080)
}

pub(super) fn is_tls_probe_port(port: u16) -> bool {
    matches!(port, 443 | 8006 | 8443)
}

pub(super) fn is_client_first_port(port: u16) -> bool {
    matches!(
        port,
        80 | 443 | 179 | 8006 | 8080 | 8291 | 8443 | 8728 | 8729
    )
}

pub fn probe_hosts_tcp(
    hosts: &[String],
    ports: &[u16],
    timeout: Duration,
    grab_banner: bool,
) -> Vec<ProbeRow> {
    probe_hosts_tcp_with_cancel(hosts, ports, timeout, grab_banner, None)
}

pub fn probe_hosts_tcp_with_cancel(
    hosts: &[String],
    ports: &[u16],
    timeout: Duration,
    grab_banner: bool,
    cancel: Option<&zerith_providers::Cancel>,
) -> Vec<ProbeRow> {
    use std::io::Read;
    use std::net::{IpAddr, TcpStream, ToSocketAddrs};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    const MAX_PROBE_WORKERS: usize = 40;

    let host_list: Vec<String> = hosts
        .iter()
        .map(|h| h.trim())
        .filter(|h| !h.is_empty())
        .map(str::to_string)
        .collect();
    if host_list.is_empty() || ports.is_empty() {
        return Vec::new();
    }

    // Resolve hostnames concurrently across a capped worker pool.
    let resolved_ips: Vec<Mutex<Option<IpAddr>>> =
        (0..host_list.len()).map(|_| Mutex::new(None)).collect();
    let dns_next = AtomicUsize::new(0);
    let dns_workers = host_list.len().min(MAX_PROBE_WORKERS);
    std::thread::scope(|s| {
        for _ in 0..dns_workers {
            s.spawn(|| loop {
                if cancel.is_some_and(zerith_providers::Cancel::is_cancelled) {
                    break;
                }
                let idx = dns_next.fetch_add(1, Ordering::Relaxed);
                if idx >= host_list.len() {
                    break;
                }
                let ip = (host_list[idx].as_str(), 0u16)
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut it| it.next())
                    .map(|sa| sa.ip());
                if let Ok(mut g) = resolved_ips[idx].lock() {
                    *g = ip;
                }
            });
        }
    });

    // Build flat ordered work items (host_idx, port) and fill DNS failures immediately.
    let total = host_list.len() * ports.len();
    let mut rows: Vec<Option<ProbeRow>> = vec![None; total];
    let mut jobs: Vec<(usize, String, IpAddr, u16)> = Vec::with_capacity(total);
    for (hi, h_name) in host_list.iter().enumerate() {
        let ip = resolved_ips[hi].lock().ok().and_then(|g| *g);
        match ip {
            Some(ip) => {
                for (pi, &port) in ports.iter().enumerate() {
                    let slot = hi * ports.len() + pi;
                    jobs.push((slot, h_name.clone(), ip, port));
                }
            }
            None => {
                for (pi, &port) in ports.iter().enumerate() {
                    let slot = hi * ports.len() + pi;
                    rows[slot] = Some(ProbeRow {
                        host: h_name.clone(),
                        resolved_ip: "-".into(),
                        port,
                        service: port_service_label(port),
                        open: false,
                        rtt_ms: None,
                        detail: "falha DNS".into(),
                    });
                }
            }
        }
    }

    if !jobs.is_empty() && !cancel.is_some_and(zerith_providers::Cancel::is_cancelled) {
        let job_next = AtomicUsize::new(0);
        let workers = jobs.len().min(MAX_PROBE_WORKERS);
        let out_slots: Vec<Mutex<Option<ProbeRow>>> =
            (0..jobs.len()).map(|_| Mutex::new(None)).collect();
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    if cancel.is_some_and(zerith_providers::Cancel::is_cancelled) {
                        break;
                    }
                    let k = job_next.fetch_add(1, Ordering::Relaxed);
                    let Some((_, ref h_name, ip, port)) = jobs.get(k) else {
                        break;
                    };
                    let ip = *ip;
                    let port = *port;
                    let ip_display = ip.to_string();
                    let row = if port == 161 {
                        let (open, rtt_ms, detail) = probe_snmp_udp(ip, timeout);
                        ProbeRow {
                            host: h_name.clone(),
                            resolved_ip: ip_display,
                            port,
                            service: port_service_label(port),
                            open,
                            rtt_ms,
                            detail,
                        }
                    } else {
                        let sock = std::net::SocketAddr::new(ip, port);
                        let started = Instant::now();
                        match TcpStream::connect_timeout(&sock, timeout) {
                            Ok(mut stream) => {
                                let rtt = started.elapsed().as_secs_f64() * 1000.0;
                                let mut banner = String::new();
                                if grab_banner {
                                    if is_http_probe_port(port) {
                                        banner = probe_http_banner(&mut stream, h_name);
                                    } else if is_tls_probe_port(port) {
                                        banner = probe_tls_subject(&mut stream, h_name);
                                    } else if !is_client_first_port(port) {
                                        let read_wait = if is_server_banner_port(port) {
                                            Duration::from_millis(250)
                                        } else {
                                            Duration::from_millis(50)
                                        };
                                        let _ = stream.set_read_timeout(Some(read_wait));
                                        let mut buf = [0u8; 128];
                                        if let Ok(n) = stream.read(&mut buf) {
                                            if n > 0 {
                                                banner = sanitize_banner_text(&buf[..n]);
                                            }
                                        }
                                    }
                                }
                                ProbeRow {
                                    host: h_name.clone(),
                                    resolved_ip: ip_display,
                                    port,
                                    service: port_service_label(port),
                                    open: true,
                                    rtt_ms: Some(rtt),
                                    detail: if banner.is_empty() {
                                        "conectado".into()
                                    } else {
                                        banner
                                    },
                                }
                            }
                            Err(e) => ProbeRow {
                                host: h_name.clone(),
                                resolved_ip: ip_display,
                                port,
                                service: port_service_label(port),
                                open: false,
                                rtt_ms: None,
                                detail: e.kind().to_string(),
                            },
                        }
                    };
                    if let Ok(mut g) = out_slots[k].lock() {
                        *g = Some(row);
                    }
                });
            }
        });
        for (k, (slot, _, _, _)) in jobs.iter().enumerate() {
            if let Ok(mut g) = out_slots[k].lock() {
                if let Some(r) = g.take() {
                    rows[*slot] = Some(r);
                }
            }
        }
    }

    rows.into_iter().flatten().collect()
}

pub(super) fn net_probe(args: &Value, _ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let mut hosts = Vec::new();
    if let Some(h) = opt_str(args, "host") {
        for expanded in expand_subnet_or_range(h, 64) {
            if !hosts.iter().any(|x| x == &expanded) {
                hosts.push(expanded);
            }
        }
    }
    if let Some(sub) = opt_str(args, "subnet") {
        for expanded in expand_subnet_or_range(sub, 64) {
            if !hosts.iter().any(|x| x == &expanded) && hosts.len() < 64 {
                hosts.push(expanded);
            }
        }
    }
    if let Some(arr) = args.get("hosts").and_then(Value::as_array) {
        for v in arr.iter().take(64) {
            if let Some(s) = v.as_str() {
                for expanded in expand_subnet_or_range(s, 64) {
                    if !hosts.iter().any(|x| x == &expanded) && hosts.len() < 64 {
                        hosts.push(expanded);
                    }
                }
            }
        }
    }
    if hosts.is_empty() {
        return Err(ToolError::BadArguments(
            "informe `host`, `hosts` ou `subnet` para `net_probe`".into(),
        ));
    }

    let default_ports: Vec<u16> = vec![22, 23, 80, 179, 443, 830, 8006, 8291, 8443, 8728, 8729];
    let mut ports: Vec<u16> = args
        .get("ports")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_u64().and_then(|p| u16::try_from(p).ok()))
                .filter(|&p| p > 0)
                .take(32)
                .collect::<Vec<u16>>()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or(default_ports);
    if args["snmp"].as_bool().unwrap_or(false) && !ports.contains(&161) && ports.len() < 32 {
        ports.push(161);
    }
    exec.check()?;

    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(1200)
        .clamp(100, 10_000);
    let grab_banner = args["grab_banner"].as_bool().unwrap_or(true);

    let rows = probe_hosts_tcp_with_cancel(
        &hosts,
        &ports,
        Duration::from_millis(timeout_ms),
        grab_banner,
        Some(exec.cancel),
    );
    exec.check()?;
    let open_count = rows.iter().filter(|r| r.open).count();
    let mut out = format!(
        "## Net Probe ({} host(s), {} porta(s) abertas de {} testadas)\n\n| Host | IP Resolvido | Porta | Serviço | Status | RTT (ms) | Banner / Detalhe |\n|---|---|---:|---|---|---:|---|",
        hosts.len(),
        open_count,
        rows.len()
    );
    for r in &rows {
        // When scanning multiple hosts (subnet sweep), only print OPEN rows or all rows if <= 3 hosts
        if hosts.len() > 3 && !r.open {
            continue;
        }
        let status = if r.open { "OPEN" } else { "CLOSED" };
        let rtt = r
            .rtt_ms
            .map(|ms| format!("{ms:.1}"))
            .unwrap_or_else(|| "-".into());
        out.push_str(&format!(
            "\n| {} | {} | {} | {} | {} | {} | {} |",
            r.host, r.resolved_ip, r.port, r.service, status, rtt, r.detail
        ));
    }

    // Auto-register discovered hosts into client's inventory when `auto_register_client` is provided
    if let Some(client_name) =
        opt_str(args, "auto_register_client").filter(|s| !s.trim().is_empty())
    {
        let root = zerith_core::Paths::resolve().root().to_path_buf();
        let inv_path = root.join("inventory.toml");
        let site = opt_str(args, "site").map(str::to_string);
        let vpn = opt_str(args, "vpn").map(str::to_string);
        let mut registered = Vec::new();

        for h in &hosts {
            exec.check()?;
            let h_rows: Vec<ProbeRow> = rows.iter().filter(|r| &r.host == h).cloned().collect();
            let Some((vendor, role, transport, port, tags)) = fingerprint_probed_host(&h_rows)
            else {
                continue;
            };
            let prefix = if tags.iter().any(|t| t == "proxmox") {
                "pve"
            } else {
                match vendor {
                    Vendor::MikrotikRouterOs => "mk",
                    Vendor::HuaweiVrp => "huawei",
                    Vendor::HuaweiOlt
                    | Vendor::ZteOlt
                    | Vendor::FiberHomeOlt
                    | Vendor::ParksOlt
                    | Vendor::VsolOlt => "olt",
                    Vendor::Datacom | Vendor::DatacomDmos | Vendor::DatacomDmswitch => "dm",
                    Vendor::VyOS => "vyos",
                    Vendor::AristaEos => "arista",
                    Vendor::Proxmox => "pve",
                    Vendor::CiscoIos | Vendor::CiscoIosXe => "cisco",
                    Vendor::FortinetFortiOs => "fw",
                    Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi => "ubnt",
                    Vendor::Linux => "vm",
                    _ => "host",
                }
            };
            let last_oct = h.rsplit('.').next().unwrap_or(h);
            let auto_name = format!("{prefix}-{last_oct}");
            let default_user = opt_str(args, "user")
                .unwrap_or(if matches!(vendor, Vendor::Linux | Vendor::Proxmox) {
                    "root"
                } else if matches!(vendor, Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi) {
                    "ubnt"
                } else {
                    "admin"
                })
                .to_string();
            let entry = DeviceEntry {
                name: auto_name.clone(),
                client: Some(client_name.to_string()),
                site: site.clone(),
                vpn: vpn.clone(),
                host: h.clone(),
                port,
                user: default_user,
                vendor,
                role,
                transport,
                tags,
                ..Default::default()
            };
            if upsert_inventory_device(&inv_path, entry).is_ok() {
                registered.push(format!(
                    "`{client_name}/{auto_name}` ({h} · {})",
                    vendor.as_str()
                ));
            }
        }
        if !registered.is_empty() {
            out.push_str(&format!(
                "\n\n### Auto-Cadastro no Inventário ({})\nDispositivos registrados automaticamente: {}",
                inv_path.display(),
                registered.join(", ")
            ));
        }
    }

    Ok(out)
}

pub(super) fn explicit_terminal_ids(args: &Value) -> Vec<String> {
    if let Some(single) = opt_str(args, "id") {
        vec![single.to_string()]
    } else if let Some(arr) = args.get("ids").and_then(Value::as_array) {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    }
}

pub(super) fn reopen_explicit_terminals(
    args: &Value,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> std::collections::HashMap<String, std::result::Result<Option<String>, String>> {
    let mut outcomes = std::collections::HashMap::new();
    let explicit_ids = explicit_terminal_ids(args);
    if explicit_ids.is_empty() {
        return outcomes;
    }
    let active = terminal::list_active_terminals();
    for req_id in explicit_ids {
        let is_alive = active.iter().any(|t| t.id == req_id && t.alive);
        if !is_alive {
            let res = reopen_if_dropped(&req_id, ctx, exec).map_err(|e| e.to_string());
            outcomes.insert(req_id, res);
        }
    }
    outcomes
}

pub(super) fn select_target_terminals(args: &Value) -> Result<Vec<terminal::TerminalSnapshot>> {
    let active = terminal::list_active_terminals();
    let explicit_ids = explicit_terminal_ids(args);
    let client_f = opt_str(args, "client").map(str::to_ascii_lowercase);
    let vendor_f = opt_str(args, "vendor").map(str::to_ascii_lowercase);

    let selected: Vec<terminal::TerminalSnapshot> = active
        .into_iter()
        .filter(|t| {
            if !t.alive {
                return false;
            }
            if !explicit_ids.is_empty() {
                return explicit_ids.iter().any(|id| id == &t.id);
            }
            if let Some(cf) = &client_f {
                if !t
                    .client
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains(cf))
                {
                    return false;
                }
            }
            if let Some(vf) = &vendor_f {
                if !t
                    .vendor
                    .as_deref()
                    .is_some_and(|v| v.to_ascii_lowercase().contains(vf))
                {
                    return false;
                }
            }
            true
        })
        .collect();

    if selected.is_empty() {
        return Err(ToolError::Failed(
            "nenhum terminal ativo compatível encontrado (abra sessões com `net_connect` primeiro)"
                .into(),
        ));
    }
    Ok(selected)
}

pub(super) type BroadcastRow = (terminal::TerminalSnapshot, Result<(String, bool)>, u128);

pub(super) fn terminal_progress_label(snap: &terminal::TerminalSnapshot) -> &str {
    snap.device
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| snap.host.as_deref().filter(|s| !s.trim().is_empty()))
        .unwrap_or(&snap.id)
}

pub(super) fn emit_terminal_progress<T>(
    exec: &Exec<'_>,
    tool: &str,
    snap: &terminal::TerminalSnapshot,
    ms: u128,
    res: &Result<T>,
) {
    let label = terminal_progress_label(snap);
    let line = match res {
        Ok(_) => format!("[ok] {label} ({ms}ms)\n"),
        Err(e) => format!("[erro] {label}: {e}\n"),
    };
    exec.host.sink().push(crate::HostEvent::ToolProgress {
        tool: tool.to_string(),
        chunk: line,
    });
}

pub(super) fn net_broadcast(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let command = str_arg(args, "command")?;
    let reopen_outcomes = reopen_explicit_terminals(args, ctx, exec);
    let targets = match select_target_terminals(args) {
        Ok(t) => t,
        Err(e) => {
            let reopen_errs: Vec<String> = reopen_outcomes
                .iter()
                .filter_map(|(id, r)| r.as_ref().err().map(|err| format!("{id}: {err}")))
                .collect();
            if reopen_errs.is_empty() {
                return Err(e);
            }
            return Err(ToolError::Failed(format!(
                "{e} (falha ao reabrir: {})",
                reopen_errs.join("; ")
            )));
        }
    };
    let auto_page = args["auto_page"].as_bool().unwrap_or(true);
    let explicit_timeout = args["timeout_secs"].as_u64();
    let workspace = ctx.workspace;
    let policy = ctx.policy;

    let results: Vec<BroadcastRow> = std::thread::scope(|s| {
        let handles: Vec<_> = targets
            .into_iter()
            .map(|snap| {
                let reopen_note = reopen_outcomes
                    .get(&snap.id)
                    .and_then(|r| r.as_ref().ok())
                    .and_then(|o| o.clone());
                s.spawn(move || {
                    let started = std::time::Instant::now();
                    let res = (|| -> Result<(String, bool)> {
                        exec.check()?;
                        let vendor = snap
                            .vendor
                            .as_deref()
                            .and_then(Vendor::parse)
                            .unwrap_or_default();
                        let (prepared, adjusted) = prepare_network_command(vendor, command)
                            .map_err(|why| {
                                ToolError::Failed(format!("não enviado pelo Zerith: {why}"))
                            })?;
                        let secs = explicit_timeout
                            .unwrap_or_else(|| slow_command_secs(vendor, &prepared).unwrap_or(20))
                            .clamp(2, 300);
                        let mut prefix = reopen_note.unwrap_or_default();
                        if let Some(adj) = adjusted {
                            prefix.push_str(&adj);
                            prefix.push('\n');
                        }
                        let mut attempt = terminal::send_session_command_with(
                            "net_broadcast",
                            &snap.id,
                            Some(&prepared),
                            None,
                            true,
                            None,
                            Duration::from_secs(secs),
                            auto_page,
                            true,
                            exec,
                        );
                        if attempt.is_err() {
                            let thread_ctx = CallCtx {
                                workspace,
                                policy,
                                memory: None,
                                scope: None,
                            };
                            if let Ok(Some(note)) = reopen_if_dropped(&snap.id, &thread_ctx, exec) {
                                prefix.push_str(&note);
                                attempt = terminal::send_session_command_with(
                                    "net_broadcast",
                                    &snap.id,
                                    Some(&prepared),
                                    None,
                                    true,
                                    None,
                                    Duration::from_secs(secs),
                                    auto_page,
                                    true,
                                    exec,
                                );
                            }
                        }
                        let (out, alive) = attempt?;
                        Ok((format!("{prefix}{out}"), alive))
                    })();
                    let ms = started.elapsed().as_millis();
                    emit_terminal_progress(exec, "net_broadcast", &snap, ms, &res);
                    (snap, res, ms)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let mut sections = Vec::with_capacity(results.len() + 2);
    sections.push(format!(
        "## Net Broadcast (`{command}` em {} host(s) em paralelo)",
        results.len()
    ));
    let mut summary_lines = Vec::new();
    let mut ok_count = 0usize;
    let mut err_count = 0usize;

    for (id, outcome) in &reopen_outcomes {
        if let Err(err) = outcome {
            err_count += 1;
            summary_lines.push(format!("- `[erro]` `{id}`: falha ao reabrir ({err})"));
            sections.push(format!("### {id} (ERRO)\n{err}"));
        }
    }

    for (snap, res, ms) in results {
        let title = snap.device.as_deref().unwrap_or(&snap.command);
        let host_label = snap.host.as_deref().unwrap_or("-");
        match res {
            Ok((out, alive)) => {
                if let Some(cli_err) = has_cli_error(&out) {
                    err_count += 1;
                    summary_lines.push(format!(
                        "- `[erro cli]` `{title}` ({} · {host_label} · {ms} ms): {cli_err}",
                        snap.id
                    ));
                } else if !alive {
                    err_count += 1;
                    summary_lines.push(format!(
                        "- `[sessão encerrou]` `{title}` ({} · {host_label} · {ms} ms)",
                        snap.id
                    ));
                } else {
                    ok_count += 1;
                    summary_lines.push(format!(
                        "- `[ok]` `{title}` ({} · {host_label} · {ms} ms)",
                        snap.id
                    ));
                }
                sections.push(format!(
                    "### {} ({} · {} · {} ms)\n```text\n{}\n```",
                    title, snap.id, host_label, ms, out
                ));
            }
            Err(e) => {
                err_count += 1;
                summary_lines.push(format!(
                    "- `[erro]` `{title}` ({} · {host_label}): {e}",
                    snap.id
                ));
                sections.push(format!(
                    "### {} ({} · {} · ERRO)\n{}",
                    title, snap.id, host_label, e
                ));
            }
        }
    }

    let total = ok_count + err_count;
    sections.push(format!(
        "### Resumo ({ok_count} ok, {err_count} erro(s), total {total})\n{}",
        summary_lines.join("\n")
    ));
    Ok(sections.join("\n\n"))
}

pub(super) fn default_backup_command_for_vendor(vendor_str: Option<&str>) -> &'static str {
    vendor_str
        .and_then(Vendor::parse)
        .unwrap_or_default()
        .profile()
        .backup
}

pub fn sanitize_path_component(raw: &str) -> String {
    let s: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        "default".into()
    } else {
        s
    }
}

pub(super) fn format_utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

pub(super) fn validate_backup_output(cfg_out: &str) -> Result<()> {
    if cfg_out.trim().is_empty() {
        return Err(ToolError::Failed(
            "captura de backup vazia; `latest.cfg` não foi alterado".into(),
        ));
    }
    if let Some(err_kind) = has_cli_error(cfg_out) {
        return Err(ToolError::Failed(format!(
            "erro CLI na captura de backup ({err_kind}); `latest.cfg` preservado"
        )));
    }
    if cfg_out.contains(terminal::UNSYNCED_NOTE)
        || cfg_out.contains("[tempo esgotado")
        || cfg_out.contains("[sem saída")
        // Refused because the command before it is still running.
        || cfg_out.contains("[não enviado pelo Zerith")
    {
        return Err(ToolError::Failed(
            "captura de backup incompleta (timeout/sem prompt); `latest.cfg` preservado".into(),
        ));
    }
    Ok(())
}

pub(super) fn write_validated_backup(
    dir: &Path,
    cfg_out: &str,
    vendor: Option<Vendor>,
) -> std::io::Result<(std::path::PathBuf, std::path::PathBuf, String)> {
    std::fs::create_dir_all(dir)?;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let stamp = format_utc_stamp(now_secs);
    let mut history_path = dir.join(format!("{stamp}.cfg"));
    if history_path.exists() {
        for suffix in 2..1000 {
            let candidate = dir.join(format!("{stamp}-{suffix}.cfg"));
            if !candidate.exists() {
                history_path = candidate;
                break;
            }
        }
    }
    std::fs::write(&history_path, cfg_out)?;

    let latest_path = dir.join("latest.cfg");
    let previous = std::fs::read_to_string(&latest_path).ok();
    if let Some(ref prev_text) = previous {
        let _ = std::fs::write(dir.join("previous.cfg"), prev_text);
    }
    std::fs::write(&latest_path, cfg_out)?;

    let diff_summary = match previous {
        Some(prev_text) => compute_hierarchical_net_diff(&prev_text, cfg_out, vendor, false),
        None => "Primeiro backup registrado para este equipamento (sem versão anterior para diff)."
            .into(),
    };
    Ok((latest_path, history_path, diff_summary))
}

pub(super) fn backup_one_terminal(
    snap: &terminal::TerminalSnapshot,
    custom_cmd: Option<&str>,
    timeout_secs: u64,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<String> {
    exec.check()?;
    let started = std::time::Instant::now();
    let res = backup_one_terminal_inner(snap, custom_cmd, timeout_secs, ctx, exec);
    emit_terminal_progress(
        exec,
        "net_backup",
        snap,
        started.elapsed().as_millis(),
        &res,
    );
    res
}

pub(super) fn backup_one_terminal_inner(
    snap: &terminal::TerminalSnapshot,
    custom_cmd: Option<&str>,
    timeout_secs: u64,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<String> {
    exec.check()?;
    if !snap.alive {
        let _ = reopen_if_dropped(&snap.id, ctx, exec);
    }
    let cmd =
        custom_cmd.unwrap_or_else(|| default_backup_command_for_vendor(snap.vendor.as_deref()));
    let (cfg_out, _alive) = terminal::send_session_command_with(
        "net_backup",
        &snap.id,
        Some(cmd),
        None,
        true,
        None,
        Duration::from_secs(timeout_secs),
        true,
        true,
        exec,
    )?;
    validate_backup_output(&cfg_out)?;

    let client_dir = sanitize_path_component(snap.client.as_deref().unwrap_or("geral"));
    let dev_raw = snap
        .device
        .as_deref()
        .and_then(|d| d.rsplit('/').next())
        .or(snap.host.as_deref())
        .unwrap_or(&snap.id);
    let dev_dir = sanitize_path_component(dev_raw);
    let backups_root =
        zerith_core::Settings::load(&zerith_core::Paths::resolve(), Some(ctx.workspace))
            .settings
            .network
            .backups_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| ctx.workspace.join("backups"));
    let dir = backups_root.join(&client_dir).join(&dev_dir);
    let vendor = snap.vendor.as_deref().and_then(Vendor::parse);
    let (latest_path, history_path, diff_summary) = write_validated_backup(&dir, &cfg_out, vendor)?;

    if let Some(dev_full) = snap.device.as_deref().filter(|s| !s.trim().is_empty()) {
        let dev_name = dev_full.rsplit('/').next().unwrap_or(dev_full).trim();
        if !dev_name.is_empty() {
            let root = zerith_core::Paths::resolve().root().to_path_buf();
            let c_part = snap
                .client
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let key = format!("{c_part}::{}", dev_name.to_ascii_lowercase());
            let v_resolved = vendor.unwrap_or(Vendor::Generic);
            super::state::record_device_observation(
                &root,
                &key,
                super::state::DeviceObservation {
                    observed_hostname: super::state::extract_hostname_from_output(
                        &cfg_out, v_resolved,
                    ),
                    detected_os: super::state::extract_os_from_output(&cfg_out, None),
                    last_reachable: Some(true),
                    last_rtt_ms: None,
                    last_detail: Some(format!("backup ok ({})", cmd)),
                },
            );
        }
    }

    Ok(format!(
        "### Backup `{}` ({})\n- **Arquivo salvo:** `{}` ({} bytes)\n- **Histórico:** `{}`\n\n{}",
        snap.device.as_deref().unwrap_or(&snap.id),
        cmd,
        latest_path.display(),
        cfg_out.len(),
        history_path.display(),
        diff_summary
    ))
}

pub(super) fn connect_inventory_device_for_backup(
    dev: &DeviceEntry,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<terminal::TerminalSnapshot> {
    let mut connect_args = json!({
        "device": dev.display_qualified_name(),
        "auto_vpn": true,
        "disable_paging": true,
    });
    if let Some(c) = dev.client.as_deref().filter(|s| !s.trim().is_empty()) {
        connect_args["client"] = json!(c);
    }
    let out = net_connect(&connect_args, ctx, exec)?;
    let term_id = out
        .lines()
        .find_map(|l| {
            l.split_whitespace()
                .next()
                .filter(|w| w.starts_with("term-"))
        })
        .ok_or_else(|| ToolError::Failed("net_connect não retornou ID de terminal".into()))?;
    terminal::list_active_terminals()
        .into_iter()
        .find(|t| t.id == term_id && t.alive)
        .ok_or_else(|| {
            ToolError::Failed(format!(
                "sessão `{term_id}` encerrada logo após conectar a `{}`",
                dev.display_qualified_name()
            ))
        })
}

pub(super) fn snapshot_matches_device(
    snap: &terminal::TerminalSnapshot,
    dev: &DeviceEntry,
) -> bool {
    if !snap.alive {
        return false;
    }
    let qual = dev.display_qualified_name().to_ascii_lowercase();
    let name_low = dev.name.trim().to_ascii_lowercase();
    let host_target = dev
        .serial_port
        .as_deref()
        .unwrap_or(&dev.host)
        .trim()
        .to_ascii_lowercase();
    if let Some(s_dev) = snap.device.as_deref() {
        let s_low = s_dev.trim().to_ascii_lowercase();
        if s_low == qual || s_low == name_low {
            return true;
        }
        // Another named device on the same address (several boxes behind one
        // NAT or jump host, each on its own port): not this one. Matching by
        // host alone backed up the first open terminal for every device.
        if !s_low.is_empty() {
            return false;
        }
    }
    if let Some(s_host) = snap.host.as_deref() {
        if !host_target.is_empty() && s_host.trim().eq_ignore_ascii_case(&host_target) {
            return true;
        }
    }
    false
}

pub(super) fn net_backup(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let _ = reopen_explicit_terminals(args, ctx, exec);
    let custom_cmd = opt_str(args, "command");
    let timeout_secs = args["timeout_secs"].as_u64().unwrap_or(45).clamp(5, 300);
    let explicit_ids = explicit_terminal_ids(args);
    let mut pre_errors: Vec<String> = Vec::new();

    let targets: Vec<terminal::TerminalSnapshot> = if !explicit_ids.is_empty() {
        select_target_terminals(args)?
    } else if let Some(device_name) = opt_str(args, "device") {
        let root = zerith_core::Paths::resolve().root().to_path_buf();
        let client_f = opt_str(args, "client");
        let inv = load_inventory(ctx.workspace, Some(&root)).map_err(ToolError::Failed)?;
        let dev = find_inventory_device(&inv, device_name, client_f).map_err(ToolError::Failed)?;
        let active = terminal::list_active_terminals();
        if let Some(existing) = active
            .into_iter()
            // Another conversation's session would only be refused.
            .find(|t| snapshot_matches_device(t, &dev) && terminal::usable_by(&t.id, exec))
        {
            vec![existing]
        } else {
            vec![connect_inventory_device_for_backup(&dev, ctx, exec)?]
        }
    } else if let Some(client_name) = opt_str(args, "client") {
        let client_low = client_name.to_ascii_lowercase();
        let mut selected: Vec<terminal::TerminalSnapshot> = terminal::list_active_terminals()
            .into_iter()
            .filter(|t| {
                t.alive
                    && terminal::usable_by(&t.id, exec)
                    && t.client
                        .as_deref()
                        .is_some_and(|c| c.to_ascii_lowercase().contains(&client_low))
            })
            .collect();
        let root = zerith_core::Paths::resolve().root().to_path_buf();
        if let Ok(inv) = load_inventory(ctx.workspace, Some(&root)) {
            for dev in inv.into_iter().filter(|d| {
                d.client
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains(&client_low))
            }) {
                exec.check()?;
                if selected.iter().any(|t| snapshot_matches_device(t, &dev)) {
                    continue;
                }
                match connect_inventory_device_for_backup(&dev, ctx, exec) {
                    Ok(snap) => selected.push(snap),
                    Err(e) => pre_errors.push(format!(
                        "### Backup `{}` (ERRO ao conectar)\n{}",
                        dev.display_qualified_name(),
                        e
                    )),
                }
            }
        }
        if selected.is_empty() {
            if !pre_errors.is_empty() {
                return Ok(pre_errors.join("\n\n---\n\n"));
            }
            return Err(ToolError::Failed(format!(
                "nenhum terminal ativo ou dispositivo no inventário encontrado para o cliente `{client_name}`"
            )));
        }
        selected
    } else {
        select_target_terminals(args)?
    };

    if targets.len() <= 1 && pre_errors.is_empty() {
        let mut reports = Vec::with_capacity(targets.len());
        for snap in &targets {
            reports.push(backup_one_terminal(
                snap,
                custom_cmd,
                timeout_secs,
                ctx,
                exec,
            )?);
        }
        return Ok(reports.join("\n\n---\n\n"));
    }

    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let workers = targets.len().clamp(1, 16);
    let slots: Vec<Mutex<Option<Result<String>>>> =
        (0..targets.len()).map(|_| Mutex::new(None)).collect();
    let workspace = ctx.workspace;
    let policy = ctx.policy;
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let thread_ctx = CallCtx {
                    workspace,
                    policy,
                    memory: None,
                    scope: None,
                };
                loop {
                    if exec.cancel.is_cancelled() {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(snap) = targets.get(idx) else { break };
                    let res =
                        backup_one_terminal(snap, custom_cmd, timeout_secs, &thread_ctx, exec);
                    if let Ok(mut g) = slots[idx].lock() {
                        *g = Some(res);
                    }
                }
            });
        }
    });
    exec.check()?;
    let mut reports = pre_errors;
    for (idx, slot) in slots.into_iter().enumerate() {
        if let Some(res) = slot.into_inner().ok().flatten() {
            match res {
                Ok(report) => reports.push(report),
                Err(e) => {
                    let label = targets[idx].device.as_deref().unwrap_or(&targets[idx].id);
                    reports.push(format!("### Backup `{label}` (ERRO)\n{e}"));
                }
            }
        }
    }
    Ok(reports.join("\n\n---\n\n"))
}
