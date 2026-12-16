//! Real-time Syslog (UDP 514) and SNMP Trap (UDP 162) listener for `zerith daemon`.
//!
//! Parses RFC 3164 / RFC 5424 Syslog datagrams and SNMPv1 / SNMPv2c traps via
//! `snmp2::Pdu::from_bytes`, appends structured JSONL events to
//! `<root>/net_events.jsonl` (secrets redacted), and dispatches critical NOC
//! alerts via Telegram with a 60-second per-source deduplication cooldown.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use snmp2::{MessageType, Pdu, Value};
use zerith_core::{Paths, Settings};
use zerith_providers::Cancel;
use zerith_security::redact;
use zerith_sessions::migrations::now_ms;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NetEvent {
    pub ts_ms: i64,
    pub kind: &'static str,
    pub source: String,
    pub severity: &'static str,
    pub summary: String,
    pub raw: String,
    pub alert: bool,
}

fn syslog_severity_name(sev: u8) -> &'static str {
    match sev & 7 {
        0 => "emerg",
        1 => "alert",
        2 => "crit",
        3 => "err",
        4 => "warn",
        5 => "notice",
        6 => "info",
        _ => "debug",
    }
}

fn is_noc_critical_text(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    let has = |needle: &str| low.contains(needle);
    (has("bgp") && (has("down") || has("notification") || has("idle") || has("hold time")))
        || (has("ospf") && (has("down") || has("exstart") || has("lost")))
        || has("link down")
        || has("link-down")
        || has("line protocol on interface") && has("down")
        || has("dyinggasp")
        || has("dying-gasp")
        || has("dying gasp")
        || has("olt") && (has("los") || has("lofi"))
        || has("losi")
        || has("pon") && has("los")
        || has("power supply") && (has("fail") || has("down") || has("fault"))
        || has("psu") && has("fail")
        || has("fan") && (has("fail") || has("fault") || has("stop"))
        || has("overtemp")
        || (has("temperature") && (has("critical") || has("high") || has("alarm")))
        || has("authentication fail")
        || has("login fail")
}

/// Parses an RFC 3164 or RFC 5424 Syslog UDP payload into a [`NetEvent`].
pub fn parse_syslog_packet(src: SocketAddr, data: &[u8]) -> Option<NetEvent> {
    let text = String::from_utf8_lossy(data)
        .trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .to_string();
    if text.is_empty() {
        return None;
    }

    let (pri_sev, body) = if let Some(after_lt) = text.strip_prefix('<') {
        if let Some((pri_str, rest)) = after_lt.split_once('>') {
            if let Ok(pri) = pri_str.trim().parse::<u16>() {
                (Some((pri & 7) as u8), rest.trim_start())
            } else {
                (None, text.as_str())
            }
        } else {
            (None, text.as_str())
        }
    } else {
        (None, text.as_str())
    };

    let sev_num = pri_sev.unwrap_or(5);
    let severity = syslog_severity_name(sev_num);

    // Extract host + message concisely across RFC 5424 and RFC 3164.
    let (reported_host, summary_msg) = parse_syslog_body(body);
    let source = match reported_host {
        Some(h) if h != "-" && !h.eq_ignore_ascii_case("localhost") => {
            format!("{} ({h})", src.ip())
        }
        _ => src.ip().to_string(),
    };
    let alert = sev_num <= 3 || is_noc_critical_text(summary_msg) || is_noc_critical_text(&text);

    let safe_summary = redact(summary_msg);
    let safe_raw = redact(&text);

    Some(NetEvent {
        ts_ms: now_ms(),
        kind: "syslog",
        source,
        severity,
        summary: safe_summary,
        raw: safe_raw,
        alert,
    })
}

fn parse_syslog_body(body: &str) -> (Option<&str>, &str) {
    // RFC 5424: "1 TIMESTAMP HOSTNAME APP-NAME PROCID MSGID SD MSG"
    if let Some(after_ver) = body.strip_prefix("1 ") {
        let mut parts = after_ver.splitn(7, ' ');
        let _ts = parts.next();
        let host = parts.next();
        let _app = parts.next();
        let _procid = parts.next();
        let _msgid = parts.next();
        let rest = parts.next();
        let msg = parts.next().or(rest).unwrap_or(after_ver).trim();
        let clean_msg = msg.strip_prefix("- ").unwrap_or(msg).trim();
        return (
            host,
            if clean_msg.is_empty() {
                body
            } else {
                clean_msg
            },
        );
    }

    // RFC 3164: "MMM DD HH:MM:SS HOST MSG..." (date header is typically 15 chars + spaces)
    let tokens: Vec<&str> = body.split_whitespace().collect();
    if tokens.len() >= 5
        && tokens[0].len() == 3
        && tokens[1].chars().all(|c| c.is_ascii_digit())
        && tokens[2].contains(':')
    {
        let host = tokens[3];
        if let Some(pos) = body.find(host) {
            let after = body[pos + host.len()..].trim();
            if !after.is_empty() {
                return (Some(host), after);
            }
        }
    }
    (None, body)
}

fn known_trap_oid_label(oid: &str) -> Option<(&'static str, bool)> {
    match oid {
        "1.3.6.1.6.3.1.1.5.1" => Some(("coldStart", true)),
        "1.3.6.1.6.3.1.1.5.2" => Some(("warmStart", false)),
        "1.3.6.1.6.3.1.1.5.3" => Some(("linkDown", true)),
        "1.3.6.1.6.3.1.1.5.4" => Some(("linkUp", false)),
        "1.3.6.1.6.3.1.1.5.5" => Some(("authenticationFailure", true)),
        "1.3.6.1.2.1.15.7.1" => Some(("bgpEstablished", false)),
        "1.3.6.1.2.1.15.7.2" => Some(("bgpBackwardTransition", true)),
        _ => None,
    }
}

fn format_snmp_value(val: &Value<'_>) -> String {
    match val {
        Value::Boolean(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Integer(n) => n.to_string(),
        Value::Counter32(n) | Value::Unsigned32(n) => n.to_string(),
        Value::Timeticks(t) => format!("{t} ticks"),
        Value::Counter64(n) => n.to_string(),
        Value::IpAddress(ip) => format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
        Value::ObjectIdentifier(oid) => oid.to_string(),
        Value::OctetString(bytes) | Value::Opaque(bytes) => match std::str::from_utf8(bytes) {
            Ok(s) if s.chars().all(|c| !c.is_control() || c == ' ') => s.to_string(),
            _ => bytes
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(":"),
        },
        _ => format!("{val:?}"),
    }
}

/// Parses an SNMPv1 or SNMPv2c Trap/Inform UDP datagram via `snmp2`.
pub fn parse_snmp_trap_packet(src: SocketAddr, data: &[u8]) -> Option<NetEvent> {
    let pdu = Pdu::from_bytes(data).ok()?;
    if !matches!(
        pdu.message_type,
        MessageType::Trap | MessageType::TrapV1 | MessageType::InformRequest
    ) {
        return None;
    }

    let mut trap_name: Option<String> = None;
    let mut alert = false;
    let mut source = src.ip().to_string();

    if let Some(v1) = &pdu.v1_trap_info {
        source = format!("{} (agent {})", src.ip(), v1.agent_addr);
        let (lbl, is_alert) = match v1.generic_trap {
            0 => ("coldStart".to_string(), true),
            1 => ("warmStart".to_string(), false),
            2 => ("linkDown".to_string(), true),
            3 => ("linkUp".to_string(), false),
            4 => ("authenticationFailure".to_string(), true),
            5 => ("egpNeighborLoss".to_string(), true),
            _ => (
                format!("enterprise({})#{}", v1.enterprise, v1.specific_trap),
                false,
            ),
        };
        trap_name = Some(lbl);
        alert |= is_alert;
    }

    let mut vb_parts = Vec::new();
    for (oid, val) in pdu.varbinds.clone() {
        let oid_s = oid.to_string();
        if oid_s == "1.3.6.1.6.3.1.1.4.1.0" {
            if let Value::ObjectIdentifier(ref t_oid) = val {
                let ts = t_oid.to_string();
                if let Some((lbl, is_alert)) = known_trap_oid_label(&ts) {
                    trap_name = Some(lbl.to_string());
                    alert |= is_alert;
                } else {
                    trap_name = Some(ts);
                }
            }
        }
        vb_parts.push(format!("{oid_s}={}", format_snmp_value(&val)));
    }

    let head = trap_name.unwrap_or_else(|| "snmpTrap".into());
    let summary_raw = if vb_parts.is_empty() {
        head.clone()
    } else {
        format!("{head} [{}]", vb_parts.join(", "))
    };
    alert |= is_noc_critical_text(&summary_raw);
    let severity = if alert { "crit" } else { "notice" };

    let safe_summary = redact(&summary_raw);
    let safe_raw = redact(&format!("community=[redacted] {summary_raw}"));

    Some(NetEvent {
        ts_ms: now_ms(),
        kind: "snmp_trap",
        source,
        severity,
        summary: safe_summary,
        raw: safe_raw,
        alert,
    })
}

/// Per-(source, trap/syslog key) alert deduplication with configurable cooldown.
pub struct AlertDedup {
    window: Duration,
    last_sent: HashMap<(String, String), Instant>,
}

impl AlertDedup {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_sent: HashMap::new(),
        }
    }

    pub fn should_alert(&mut self, source: &str, key: &str, now: Instant) -> bool {
        let window = self.window;
        self.last_sent
            .retain(|_, ts| now.saturating_duration_since(*ts) < window);
        let map_key = (source.to_string(), key.to_string());
        if let Some(prev) = self.last_sent.get(&map_key) {
            if now.saturating_duration_since(*prev) < window {
                return false;
            }
        }
        self.last_sent.insert(map_key, now);
        true
    }
}

fn append_event_jsonl(path: &Path, ev: &NetEvent) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    let line = serde_json::to_string(ev).unwrap_or_else(|_| "{}".into());
    writeln!(f, "{line}")
}

fn alert_dedup_key(ev: &NetEvent) -> String {
    ev.summary.chars().take(64).collect()
}

pub struct NetEventListener {
    cancel: Cancel,
    threads: Vec<std::thread::JoinHandle<()>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub syslog_addr: Option<SocketAddr>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub trap_addr: Option<SocketAddr>,
}

impl NetEventListener {
    pub fn spawn(
        paths: &Paths,
        syslog_bind: Option<String>,
        trap_bind: Option<String>,
        cancel: Cancel,
    ) -> std::result::Result<Option<Self>, String> {
        if syslog_bind.is_none() && trap_bind.is_none() {
            return Ok(None);
        }

        let log_path = paths.root().join("net_events.jsonl");
        let shared_lock = Arc::new(Mutex::new(()));
        let dedup = Arc::new(Mutex::new(AlertDedup::new(Duration::from_secs(60))));
        let mut threads = Vec::new();
        let mut syslog_addr = None;
        let mut trap_addr = None;

        if let Some(bind) = syslog_bind {
            let sock = UdpSocket::bind(&bind)
                .map_err(|e| format!("falha ao abrir Syslog UDP em `{bind}`: {e}"))?;
            let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
            let local = sock.local_addr().ok();
            syslog_addr = local;
            eprintln!(
                "zerith: Syslog listener ativo em `{bind}` -> {}",
                log_path.display()
            );
            threads.push(spawn_udp_loop(
                sock,
                "zerith-syslog",
                paths.clone(),
                log_path.clone(),
                Arc::clone(&shared_lock),
                Arc::clone(&dedup),
                cancel.clone(),
                parse_syslog_packet,
            ));
        }

        if let Some(bind) = trap_bind {
            let sock = UdpSocket::bind(&bind)
                .map_err(|e| format!("falha ao abrir SNMP Trap UDP em `{bind}`: {e}"))?;
            let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
            let local = sock.local_addr().ok();
            trap_addr = local;
            eprintln!(
                "zerith: SNMP Trap listener ativo em `{bind}` -> {}",
                log_path.display()
            );
            threads.push(spawn_udp_loop(
                sock,
                "zerith-snmptrap",
                paths.clone(),
                log_path,
                shared_lock,
                dedup,
                cancel.clone(),
                parse_snmp_trap_packet,
            ));
        }

        Ok(Some(Self {
            cancel,
            threads,
            syslog_addr,
            trap_addr,
        }))
    }
}

impl Drop for NetEventListener {
    fn drop(&mut self) {
        self.cancel.cancel();
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_udp_loop(
    sock: UdpSocket,
    thread_name: &'static str,
    paths: Paths,
    log_path: PathBuf,
    write_lock: Arc<Mutex<()>>,
    dedup: Arc<Mutex<AlertDedup>>,
    cancel: Cancel,
    parser: fn(SocketAddr, &[u8]) -> Option<NetEvent>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(thread_name.into())
        .spawn(move || {
            let mut buf = [0u8; 65_535];
            while !cancel.is_cancelled() {
                match sock.recv_from(&mut buf) {
                    Ok((len, src)) => {
                        let Some(ev) = parser(src, &buf[..len]) else {
                            continue;
                        };
                        {
                            let _g = write_lock.lock().unwrap_or_else(|e| e.into_inner());
                            if let Err(e) = append_event_jsonl(&log_path, &ev) {
                                eprintln!("zerith: falha gravando net_events.jsonl: {e}");
                            }
                        }
                        if ev.alert {
                            let allow = {
                                let mut d = dedup.lock().unwrap_or_else(|e| e.into_inner());
                                d.should_alert(&ev.source, &alert_dedup_key(&ev), Instant::now())
                            };
                            if allow {
                                eprintln!(
                                    "zerith: ALERTA [{}][{}] {}: {}",
                                    ev.kind, ev.severity, ev.source, ev.summary
                                );
                                let settings = Settings::load(&paths, None).settings;
                                let alert_msg = format!(
                                    "ALERTA NOC ({} · {}): `{}`\n{}",
                                    ev.kind, ev.severity, ev.source, ev.summary
                                );
                                crate::daemon::maybe_alert_telegram(&settings, &alert_msg);
                            }
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
        })
        .expect("spawn net event udp thread")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn dummy_src() -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 68, 1, 1)), 51400)
    }

    #[test]
    fn parses_rfc3164_and_rfc5424_syslog_and_classifies_noc_alerts() {
        let rfc3164_bgp = b"<187>Dec 16 01:02:03 borda-amauri bgpd[412]: %BGP-5-ADJCHANGE: neighbor 172.16.0.2 Down BGP Notification sent";
        let ev1 = parse_syslog_packet(dummy_src(), rfc3164_bgp).unwrap();
        assert_eq!(ev1.kind, "syslog");
        assert_eq!(ev1.severity, "err");
        assert!(ev1.source.contains("borda-amauri"), "{}", ev1.source);
        assert!(ev1.alert);

        let rfc5424_olt =
            b"<134>1 2026-12-16T01:02:03Z olt-01 gpon 99 - - ONU 0/1/4:12 went offline (DyingGasp)";
        let ev2 = parse_syslog_packet(dummy_src(), rfc5424_olt).unwrap();
        assert_eq!(ev2.severity, "info");
        assert!(ev2.source.contains("olt-01"));
        assert!(ev2.alert, "DyingGasp must trigger alert");

        let benign = b"<190>1 2026-12-16T01:02:03Z sw-01 sshd 100 - - Accepted publickey for admin";
        let ev3 = parse_syslog_packet(dummy_src(), benign).unwrap();
        assert_eq!(ev3.severity, "info");
        assert!(!ev3.alert);
    }

    fn ber_wrap(tag: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = payload.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len <= 0xFF {
            out.push(0x81);
            out.push(len as u8);
        } else {
            out.push(0x82);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        }
        out.extend_from_slice(payload);
        out
    }

    fn ber_oid(arcs: &[u32]) -> Vec<u8> {
        let mut b = Vec::new();
        b.push((arcs[0] * 40 + arcs[1]) as u8);
        for &arc in &arcs[2..] {
            let mut v = arc;
            let mut parts = vec![(v & 0x7F) as u8];
            v >>= 7;
            while v > 0 {
                parts.push(((v & 0x7F) as u8) | 0x80);
                v >>= 7;
            }
            parts.reverse();
            b.extend_from_slice(&parts);
        }
        ber_wrap(0x06, &b)
    }

    fn build_v2c_linkdown_trap(community: &str) -> Vec<u8> {
        let mut vb1 = ber_oid(&[1, 3, 6, 1, 2, 1, 1, 3, 0]);
        vb1.extend_from_slice(&ber_wrap(0x43, &[0x01, 0x02])); // TimeTicks
        let vb1 = ber_wrap(0x30, &vb1);

        let mut vb2 = ber_oid(&[1, 3, 6, 1, 6, 3, 1, 1, 4, 1, 0]);
        vb2.extend_from_slice(&ber_oid(&[1, 3, 6, 1, 6, 3, 1, 1, 5, 3])); // linkDown
        let vb2 = ber_wrap(0x30, &vb2);

        let mut vb3 = ber_oid(&[1, 3, 6, 1, 2, 1, 2, 2, 1, 2, 10]);
        vb3.extend_from_slice(&ber_wrap(0x04, b"ether1-uplink"));
        let vb3 = ber_wrap(0x30, &vb3);

        let mut vbs = Vec::new();
        vbs.extend_from_slice(&vb1);
        vbs.extend_from_slice(&vb2);
        vbs.extend_from_slice(&vb3);
        let varbinds_seq = ber_wrap(0x30, &vbs);

        let mut pdu_body = Vec::new();
        pdu_body.extend_from_slice(&ber_wrap(0x02, &[0x01])); // req_id
        pdu_body.extend_from_slice(&ber_wrap(0x02, &[0x00])); // err_status
        pdu_body.extend_from_slice(&ber_wrap(0x02, &[0x00])); // err_index
        pdu_body.extend_from_slice(&varbinds_seq);
        let trap_pdu = ber_wrap(0xA7, &pdu_body);

        let mut msg = Vec::new();
        msg.extend_from_slice(&ber_wrap(0x02, &[0x01])); // version = 1 (v2c)
        msg.extend_from_slice(&ber_wrap(0x04, community.as_bytes()));
        msg.extend_from_slice(&trap_pdu);
        ber_wrap(0x30, &msg)
    }

    #[test]
    fn parses_snmp_v2c_linkdown_trap_and_redacts_community() {
        let pkt = build_v2c_linkdown_trap("secret-comm");
        let ev = parse_snmp_trap_packet(dummy_src(), &pkt).expect("valid v2c trap");
        assert_eq!(ev.kind, "snmp_trap");
        assert!(ev.alert);
        assert!(ev.summary.contains("linkDown"), "{}", ev.summary);
        assert!(ev.summary.contains("ether1-uplink"), "{}", ev.summary);
        assert!(!ev.raw.contains("secret-comm"));
    }

    #[test]
    fn alert_dedup_enforces_60s_cooldown() {
        let mut dedup = AlertDedup::new(Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(dedup.should_alert("10.0.0.1", "linkDown", t0));
        assert!(!dedup.should_alert("10.0.0.1", "linkDown", t0 + Duration::from_secs(15)));
        assert!(dedup.should_alert("10.0.0.2", "linkDown", t0 + Duration::from_secs(15)));
        assert!(dedup.should_alert("10.0.0.1", "linkDown", t0 + Duration::from_secs(61)));
    }

    #[test]
    fn loopback_udp_listener_persists_jsonl_events_and_stops_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(tmp.path());
        let cancel = Cancel::default();
        let listener = NetEventListener::spawn(
            &paths,
            Some("127.0.0.1:0".into()),
            Some("127.0.0.1:0".into()),
            cancel.clone(),
        )
        .unwrap()
        .expect("listener started");

        let sys_addr = listener.syslog_addr.unwrap();
        let trap_addr = listener.trap_addr.unwrap();

        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender
            .send_to(
                b"<131>Dec 16 01:05:00 pop-sp bgpd: BGP session down",
                sys_addr,
            )
            .unwrap();
        sender
            .send_to(&build_v2c_linkdown_trap("public"), trap_addr)
            .unwrap();

        let log_path = tmp.path().join("net_events.jsonl");
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut content = String::new();
        while Instant::now() < deadline {
            if let Ok(txt) = std::fs::read_to_string(&log_path) {
                content = txt;
                if content.lines().count() >= 2 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        assert!(content.contains("\"kind\":\"syslog\""), "{content}");
        assert!(content.contains("\"kind\":\"snmp_trap\""), "{content}");
        assert!(content.contains("linkDown"), "{content}");

        drop(listener);
        assert!(cancel.is_cancelled());
    }
}
