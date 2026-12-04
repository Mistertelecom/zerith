//! Passive device state cache (`inventory_state.json`), multi-vendor
//! hostname/OS extraction, and client VPN reachability evaluation.
//!
//! Nothing here polls devices in the background and nothing ever mutates the
//! user-chosen `name` inside `inventory.toml`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::{tunnel_for, DeviceEntry, SystemTunnel, Vendor, WireGuardProfile};

const STATE_FILE_NAME: &str = "inventory_state.json";
static STATE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceObservedState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_os: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_reachable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_rtt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_detail: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DeviceObservation {
    pub observed_hostname: Option<String>,
    pub detected_os: Option<String>,
    pub last_reachable: Option<bool>,
    pub last_rtt_ms: Option<u64>,
    pub last_detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientVpnStatus {
    pub vpn_name: Option<String>,
    /// `"up"` | `"down"` | `"routed"` | `"unrouted"` | `"direct"`
    pub state: String,
    pub tunnel: Option<String>,
    pub routes: Vec<String>,
    pub routed_devices: usize,
    pub total_ip_devices: usize,
    pub profile_saved: bool,
    pub summary: String,
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn clean_opt(s: Option<String>, max_len: usize) -> Option<String> {
    s.map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(|v| {
            let mut out: String = v.chars().take(max_len).collect();
            if v.chars().count() > max_len {
                out.push('…');
            }
            out
        })
}

/// Loads passive observed states from `<root>/inventory_state.json`.
pub fn load_device_states(root: &Path) -> BTreeMap<String, DeviceObservedState> {
    let _g = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    load_device_states_locked(root)
}

fn load_device_states_locked(root: &Path) -> BTreeMap<String, DeviceObservedState> {
    let path = root.join(STATE_FILE_NAME);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    serde_json::from_str::<BTreeMap<String, DeviceObservedState>>(&raw).unwrap_or_default()
}

fn apply_observation(entry: &mut DeviceObservedState, obs: DeviceObservation, now: i64) {
    if let Some(h) = clean_opt(obs.observed_hostname, 64) {
        entry.observed_hostname = Some(h);
    }
    if let Some(os) = clean_opt(obs.detected_os, 96) {
        entry.detected_os = Some(os);
    }
    if let Some(reach) = obs.last_reachable {
        entry.last_reachable = Some(reach);
        entry.last_seen_at = Some(now);
    }
    if let Some(rtt) = obs.last_rtt_ms {
        entry.last_rtt_ms = Some(rtt);
    }
    if let Some(detail) = clean_opt(obs.last_detail, 180) {
        entry.last_detail = Some(detail);
    }
}

fn write_device_states_locked(root: &Path, map: &BTreeMap<String, DeviceObservedState>) {
    if let Some(parent) = root.join(STATE_FILE_NAME).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string_pretty(map) else {
        return;
    };
    let final_path = root.join(STATE_FILE_NAME);
    let tmp_path = root.join(format!("{STATE_FILE_NAME}.tmp"));
    if std::fs::write(&tmp_path, json).is_ok() {
        let _ = std::fs::rename(&tmp_path, &final_path);
    }
}

/// Merges and atomically persists a passive device observation into
/// `<root>/inventory_state.json`.
pub fn record_device_observation(root: &Path, composite_key: &str, obs: DeviceObservation) {
    record_device_observations_batch(root, &[(composite_key.to_string(), obs)]);
}

/// Merges and atomically persists a batch of observations in a single disk write.
pub fn record_device_observations_batch(root: &Path, items: &[(String, DeviceObservation)]) {
    if items.is_empty() {
        return;
    }
    let now = unix_now();
    let _g = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_device_states_locked(root);
    let mut touched = false;
    for (raw_key, obs) in items {
        let key = raw_key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let entry = map.entry(key).or_default();
        apply_observation(entry, obs.clone(), now);
        touched = true;
    }
    if touched {
        write_device_states_locked(root, &map);
    }
}

fn strip_ansi_simple(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            continue;
        }
        if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn is_valid_hostname(raw: &str) -> bool {
    let t = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if t.is_empty() || t.len() > 64 {
        return false;
    }
    if !t
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return false;
    }
    if !t.chars().any(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    let low = t.to_ascii_lowercase();
    !matches!(
        low.as_str(),
        "login"
            | "username"
            | "user"
            | "password"
            | "passphrase"
            | "localhost"
            | "unknown"
            | "switch"
            | "router"
            | "device"
            | "prompt"
            | "more"
            | "ok"
            | "enable"
            | "config"
            | "configure"
            | "system"
    )
}

fn normalize_candidate(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim_start_matches('~');
    // IOS-XR node prefix like RP/0/RP0/CPU0:CORE-XR
    let no_xr = if let Some((_, rhs)) = trimmed.rsplit_once(':') {
        if trimmed.contains('/') {
            rhs
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    let clean = no_xr.trim();
    is_valid_hostname(clean).then(|| clean.to_string())
}

/// Extracts the real device hostname from banners, prompts, or config snippets
/// across supported vendors without mutating `inventory.toml`.
pub fn extract_hostname_from_output(text: &str, vendor: Vendor) -> Option<String> {
    let cleaned = strip_ansi_simple(text);
    if cleaned.trim().is_empty() {
        return None;
    }

    let re_mk_identity =
        Regex::new(r#"(?im)^\s*(?:/system\s+identity\s+set\s+name=|set\s+name=)"?([^\s"]+)"?"#)
            .ok()?;
    let re_cfg_hostname = Regex::new(r#"(?im)^\s*(?:hostname|sysname)\s+"?([^\s";#]+)"?"#).ok()?;
    let re_junos_cfg = Regex::new(r#"(?im)^\s*set\s+system\s+host-name\s+"?([^\s";]+)"?"#).ok()?;

    for line in cleaned.lines().rev() {
        let l = line.trim();
        if let Some(cap) = re_mk_identity.captures(l) {
            if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                return Some(h);
            }
        }
        if let Some(cap) = re_junos_cfg.captures(l) {
            if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                return Some(h);
            }
        }
        if let Some(cap) = re_cfg_hostname.captures(l) {
            if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                return Some(h);
            }
        }
    }

    // Prompt patterns inspected bottom-up (the active logged-in prompt is last).
    let re_mk_prompt = Regex::new(r#"^\[[^\s@\]/]+@([^\s\]/]+)\]\s*(?:/[^\s>]*)?[>#]\s*$"#).ok()?;
    let re_huawei_angle = Regex::new(r#"^<~?([^\s<>]+)>\s*$"#).ok()?;
    let re_huawei_bracket = Regex::new(r#"^\[~?([^\s\[\]\-\/]+)(?:-[^\]]+)?\]\s*$"#).ok()?;
    let re_user_at_host =
        Regex::new(r#"^(?:\{[^\}]+\}\s*)?[\w.\-]+@([^\s:@~>#%$]+)(?::[^\s>#$]+)?[>#%$]\s*$"#)
            .ok()?;
    let re_forti_prompt = Regex::new(r#"^([^\s(#$]+)(?:\s+\([^\)]+\))?\s+[#$]\s*$"#).ok()?;
    let re_cisco_prompt = Regex::new(
        r#"^([A-Za-z0-9][A-Za-z0-9._\-/:]{1,63})(?:\([^\)]+\))?[>#](?:\s*$|\s*(?:show|display|ping|traceroute|conf(?:igure)?|wr(?:ite)?|exit|quit|terminal)\b)"#,
    )
    .ok()?;

    for line in cleaned.lines().rev() {
        let mut l = line.trim();
        loop {
            let low = l.to_ascii_lowercase();
            let rest = [
                "login:",
                "login as:",
                "username:",
                "user name:",
                "user:",
                "password:",
                "passphrase:",
            ]
            .iter()
            .find_map(|p| low.starts_with(p).then(|| l[p.len()..].trim_start()));
            match rest {
                Some(r) => l = r,
                None => break,
            }
        }
        if l.is_empty() || l.starts_with("SSH-") {
            continue;
        }
        if let Some(cap) = re_mk_prompt.captures(l) {
            if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                return Some(h);
            }
        }
        if matches!(vendor, Vendor::HuaweiVrp | Vendor::HuaweiOlt) {
            if let Some(cap) = re_huawei_angle.captures(l) {
                if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                    return Some(h);
                }
            }
            if let Some(cap) = re_huawei_bracket.captures(l) {
                if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                    return Some(h);
                }
            }
        } else if let Some(cap) = re_huawei_angle.captures(l) {
            if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                return Some(h);
            }
        }

        if let Some(cap) = re_user_at_host.captures(l) {
            if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                return Some(h);
            }
        }
        if vendor == Vendor::FortinetFortiOs {
            if let Some(cap) = re_forti_prompt.captures(l) {
                if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                    return Some(h);
                }
            }
        }
        if let Some(cap) = re_cisco_prompt.captures(l) {
            if let Some(h) = cap.get(1).and_then(|m| normalize_candidate(m.as_str())) {
                return Some(h);
            }
        }
    }

    None
}

/// Extracts a concise OS/firmware description from an SSH/Telnet banner or CLI output.
pub fn extract_os_from_output(text: &str, banner: Option<&str>) -> Option<String> {
    let combined = match banner {
        Some(b) if !b.trim().is_empty() => format!("{b}\n{text}"),
        _ => text.to_string(),
    };
    let clean = strip_ansi_simple(&combined);
    if clean.trim().is_empty() {
        return None;
    }

    let patterns: &[(&str, &str)] = &[
        (r"(?i)MikroTik\s+RouterOS\s+([0-9][^\s,;]+)", "RouterOS "),
        (
            r"(?im)RouterOS\s+v?([0-9]+\.[0-9]+(?:\.[0-9]+)?[^\s,;]*)",
            "RouterOS ",
        ),
        (
            r"(?im)Cisco\s+IOS\s+XE\s+Software[^\n]*?Version\s+([^\s,]+)",
            "Cisco IOS-XE ",
        ),
        (
            r"(?im)Cisco\s+IOS\s+XR\s+Software[^\n]*?Version\s+([^\s,]+)",
            "Cisco IOS-XR ",
        ),
        (
            r"(?im)Cisco\s+Nexus\s+Operating\s+System[^\n]*?(?:NXOS|system):\s*version\s+([^\s,]+)",
            "Cisco NX-OS ",
        ),
        (
            r"(?im)Cisco\s+IOS\s+Software[^\n]*?Version\s+([^\s,]+)",
            "Cisco IOS ",
        ),
        (
            r"(?im)VRP\s*\(R\)\s*software,\s*Version\s+([^\s,\)]+(?:\s*\([^\)]+\))?)",
            "Huawei VRP ",
        ),
        (r"(?im)Huawei\s+(MA\d+\w*)[^\n]*(V\d+R\d+C\d+)", "Huawei "),
        (
            r"(?im)DmOS\s+(?:version\s+)?v?([0-9]+\.[0-9]+[^\s,;]*)",
            "DmOS ",
        ),
        (r"(?im)ZXAN[^\n]*\b(V[0-9]+\.[0-9]+[^\s,;]*)", "ZTE OLT "),
        (r"(?im)\bJUNOS\s+([0-9][^\s\]\),;]+)", "Junos "),
        (r"(?im)\bVyOS\s+([0-9][^\s,;]+)", "VyOS "),
        (r"(?im)\bEdgeOS\s+v?([0-9][^\s,;]+)", "EdgeOS "),
        (
            r"(?im)\bForti(?:OS|Gate)[^\n]*\bv([0-9]+\.[0-9]+[^\s,;]*)",
            "FortiOS ",
        ),
        (r"(?im)Proxmox\s+VE\s+([0-9][^\s,;]+)", "Proxmox VE "),
    ];

    for (pat, prefix) in patterns {
        if let Ok(re) = Regex::new(pat) {
            if let Some(cap) = re.captures(&clean) {
                let tail = (1..cap.len())
                    .filter_map(|i| cap.get(i).map(|m| m.as_str().trim()))
                    .collect::<Vec<_>>()
                    .join(" ");
                if !tail.is_empty() {
                    return clean_opt(Some(format!("{prefix}{tail}")), 64);
                }
            }
        }
    }

    if let Ok(re_ssh) = Regex::new(r"(?m)SSH-[0-9.]+-([^\r\n\s]+)(?:\s+([^\r\n]+))?") {
        if let Some(cap) = re_ssh.captures(&clean) {
            let ident = cap.get(1).map_or("", |m| m.as_str());
            let extra = cap.get(2).map_or("", |m| m.as_str().trim());
            let low = ident.to_ascii_lowercase();
            let os = if low.contains("rosssh") {
                Some("MikroTik RouterOS (SSH)".to_string())
            } else if low.contains("cisco") {
                Some(format!("Cisco ({ident})"))
            } else if low.contains("huawei") || low.contains("h3c") {
                Some(format!("Huawei ({ident})"))
            } else if low.starts_with("openssh") {
                if extra.is_empty() {
                    Some(ident.replace('_', " "))
                } else {
                    Some(format!("{} · {extra}", ident.replace('_', " ")))
                }
            } else if !ident.is_empty() {
                Some(ident.to_string())
            } else {
                None
            };
            if os.is_some() {
                return clean_opt(os, 64);
            }
        }
    }

    None
}

fn first_hop_ipv4(dev: &DeviceEntry) -> Option<Ipv4Addr> {
    let raw = dev
        .jump_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| dev.host.trim());
    let without_user = raw.rsplit_once('@').map_or(raw, |(_, h)| h);
    let host_only = without_user
        .rsplit_once(':')
        .filter(|(_, p)| p.parse::<u16>().is_ok())
        .map_or(without_user, |(h, _)| h)
        .trim_matches(['[', ']']);
    host_only.parse::<Ipv4Addr>().ok()
}

fn is_non_global_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private() || ip.is_link_local() || (o[0] == 100 && (64..=127).contains(&o[1]))
}

/// Evaluates whether a client's VPN / private network is currently reachable
/// based on WireGuard tunnels active on the OS and device IPs.
pub fn evaluate_client_vpn_status(
    client_vpn: Option<&str>,
    devices: &[DeviceEntry],
    active_tunnels: &[SystemTunnel],
    saved_profiles: &[WireGuardProfile],
) -> ClientVpnStatus {
    let explicit_vpn = client_vpn
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            devices
                .iter()
                .find_map(|d| d.vpn.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_string)
        });

    let mut matched_tunnels = BTreeSet::new();
    let mut matched_routes = BTreeSet::new();
    let mut routed_devices = 0usize;
    let mut total_ip_devices = 0usize;
    let mut private_devices = 0usize;

    for dev in devices {
        if let Some(ip) = first_hop_ipv4(dev) {
            total_ip_devices += 1;
            if is_non_global_ipv4(ip) {
                private_devices += 1;
            }
            let host_str = ip.to_string();
            if let Some((tun, route)) = tunnel_for(active_tunnels, &host_str) {
                routed_devices += 1;
                matched_tunnels.insert(tun);
                matched_routes.insert(route);
            }
        }
    }

    if let Some(vpn_name) = explicit_vpn {
        let active = active_tunnels
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(&vpn_name));
        let profile = saved_profiles
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(&vpn_name));
        let profile_saved = profile.is_some();

        if let Some(tun) = active {
            let mut routes: Vec<String> = matched_routes.into_iter().collect();
            if routes.is_empty() {
                routes.extend(tun.routes.iter().take(2).cloned());
            }
            let route_hint = routes
                .first()
                .map(|r| format!(" · {r}"))
                .unwrap_or_default();
            return ClientVpnStatus {
                vpn_name: Some(vpn_name.clone()),
                state: "up".into(),
                tunnel: Some(tun.name.clone()),
                routes,
                routed_devices,
                total_ip_devices,
                profile_saved,
                summary: format!("VPN {vpn_name} ativa{route_hint}"),
            };
        }

        let prof_routes = profile.map(|p| p.allowed_ips.clone()).unwrap_or_default();
        return ClientVpnStatus {
            vpn_name: Some(vpn_name.clone()),
            state: "down".into(),
            tunnel: matched_tunnels.into_iter().next(),
            routes: prof_routes,
            routed_devices,
            total_ip_devices,
            profile_saved,
            summary: format!("VPN {vpn_name} desligada"),
        };
    }

    if routed_devices > 0 {
        let tunnel_list: Vec<String> = matched_tunnels.iter().cloned().collect();
        let primary = tunnel_list.first().cloned();
        let routes: Vec<String> = matched_routes.into_iter().collect();
        let summary = if routed_devices == total_ip_devices {
            format!("Via túnel {}", tunnel_list.join(", "))
        } else {
            format!(
                "Via túnel {} ({routed_devices}/{total_ip_devices})",
                tunnel_list.join(", ")
            )
        };
        return ClientVpnStatus {
            vpn_name: None,
            state: "routed".into(),
            tunnel: primary,
            routes,
            routed_devices,
            total_ip_devices,
            profile_saved: false,
            summary,
        };
    }

    if private_devices > 0 && active_tunnels.is_empty() {
        return ClientVpnStatus {
            vpn_name: None,
            state: "unrouted".into(),
            tunnel: None,
            routes: Vec::new(),
            routed_devices: 0,
            total_ip_devices,
            profile_saved: false,
            summary: "Rede privada (sem VPN ativa)".into(),
        };
    }

    ClientVpnStatus {
        vpn_name: None,
        state: "direct".into(),
        tunnel: None,
        routes: Vec::new(),
        routed_devices: 0,
        total_ip_devices,
        profile_saved: false,
        summary: "Acesso direto".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn extracts_real_hostname_across_many_network_vendors() {
        assert_eq!(
            extract_hostname_from_output(
                "MikroTik RouterOS 7.16.2\n[admin@BORDA-CLIENTEX-RB5009] > ",
                Vendor::MikrotikRouterOs
            )
            .as_deref(),
            Some("BORDA-CLIENTEX-RB5009")
        );
        assert_eq!(
            extract_hostname_from_output(
                "Cisco IOS Software\nCORE-SP-01#show version",
                Vendor::CiscoIos
            )
            .as_deref(),
            Some("CORE-SP-01")
        );
        assert_eq!(
            extract_hostname_from_output(
                "Cisco IOS Software, Version 15.2\nCORE-SP-01(config-if)#",
                Vendor::CiscoIosXe
            )
            .as_deref(),
            Some("CORE-SP-01")
        );
        assert_eq!(
            extract_hostname_from_output("RP/0/RP0/CPU0:PE-BGP-RJ#", Vendor::CiscoXr).as_deref(),
            Some("PE-BGP-RJ")
        );
        assert_eq!(
            extract_hostname_from_output("<HUAWEI-NE8000-01>", Vendor::HuaweiVrp).as_deref(),
            Some("HUAWEI-NE8000-01")
        );
        assert_eq!(
            extract_hostname_from_output("MA5800-CENTRO-01#", Vendor::HuaweiOlt).as_deref(),
            Some("MA5800-CENTRO-01")
        );
        assert_eq!(
            extract_hostname_from_output("noc@OLT-DM4610-SUL#", Vendor::DatacomDmos).as_deref(),
            Some("OLT-DM4610-SUL")
        );
        assert_eq!(
            extract_hostname_from_output("C320-ZTE-NORTE(config)#", Vendor::ZteOlt).as_deref(),
            Some("C320-ZTE-NORTE")
        );
        assert_eq!(
            extract_hostname_from_output("FW-FILIAL-01 (global) #", Vendor::FortinetFortiOs)
                .as_deref(),
            Some("FW-FILIAL-01")
        );
        assert_eq!(
            extract_hostname_from_output("{master:0}\nnoc@MX204-BORDA>", Vendor::JuniperJunos)
                .as_deref(),
            Some("MX204-BORDA")
        );
        assert_eq!(
            extract_hostname_from_output("vyos@EDGE-VRRP-01:~$", Vendor::VyOS).as_deref(),
            Some("EDGE-VRRP-01")
        );
        assert_eq!(
            extract_hostname_from_output("root@pve-hypervisor-02:~#", Vendor::Proxmox).as_deref(),
            Some("pve-hypervisor-02")
        );
        assert_eq!(
            extract_hostname_from_output("sysname CORESW-HUAWEI-02", Vendor::HuaweiVrp).as_deref(),
            Some("CORESW-HUAWEI-02")
        );
    }

    #[test]
    fn extracts_concise_os_from_banners_and_outputs() {
        assert_eq!(
            extract_os_from_output("MikroTik RouterOS 7.16.2 (stable)", Some("SSH-2.0-ROSSSH"))
                .as_deref(),
            Some("RouterOS 7.16.2")
        );
        assert_eq!(
            extract_os_from_output(
                "Cisco IOS Software, C2960 Software, Version 15.2(4)E7",
                None
            )
            .as_deref(),
            Some("Cisco IOS 15.2(4)E7")
        );
        assert_eq!(
            extract_os_from_output("VRP (R) software, Version 8.210 (NE40E V800R021C10)", None)
                .as_deref(),
            Some("Huawei VRP 8.210 (NE40E V800R021C10)")
        );
        assert_eq!(
            extract_os_from_output("", Some("SSH-2.0-OpenSSH_9.6p1 Ubuntu-3ubuntu13")).as_deref(),
            Some("OpenSSH 9.6p1 · Ubuntu-3ubuntu13")
        );
    }

    #[test]
    fn passive_state_persists_and_merges_without_dropping_learned_fields() {
        let dir = tempfile::tempdir().unwrap();
        record_device_observation(
            dir.path(),
            "alphan::borda-apelido",
            DeviceObservation {
                observed_hostname: Some("RB5009-ALPHAN-REAL".into()),
                detected_os: Some("RouterOS 7.16.2".into()),
                last_reachable: Some(true),
                last_rtt_ms: Some(12),
                last_detail: Some("TCP 22 ok".into()),
            },
        );
        record_device_observation(
            dir.path(),
            "alphan::borda-apelido",
            DeviceObservation {
                observed_hostname: None,
                detected_os: None,
                last_reachable: Some(false),
                last_rtt_ms: None,
                last_detail: Some("timeout".into()),
            },
        );
        let loaded = load_device_states(dir.path());
        let st = loaded.get("alphan::borda-apelido").unwrap();
        assert_eq!(st.observed_hostname.as_deref(), Some("RB5009-ALPHAN-REAL"));
        assert_eq!(st.detected_os.as_deref(), Some("RouterOS 7.16.2"));
        assert_eq!(st.last_reachable, Some(false));
        assert_eq!(st.last_detail.as_deref(), Some("timeout"));
    }

    #[test]
    fn evaluates_client_vpn_status_across_up_down_routed_and_unrouted() {
        let dev_priv = DeviceEntry {
            name: "core".into(),
            host: "10.20.1.1".into(),
            ..DeviceEntry::default()
        };
        let tunnels = vec![SystemTunnel {
            name: "wg-alphan".into(),
            address: Some("10.99.0.2".into()),
            routes: vec!["10.20.0.0/16".into()],
        }];
        let profiles = vec![WireGuardProfile {
            name: "wg-alphan".into(),
            path: PathBuf::from("wg-alphan.conf"),
            address: Some("10.99.0.2/32".into()),
            allowed_ips: vec!["10.20.0.0/16".into()],
            endpoint: None,
        }];

        let up = evaluate_client_vpn_status(
            Some("wg-alphan"),
            std::slice::from_ref(&dev_priv),
            &tunnels,
            &profiles,
        );
        assert_eq!(up.state, "up");
        assert!(up.profile_saved);
        assert_eq!(up.routed_devices, 1);

        let down = evaluate_client_vpn_status(
            Some("wg-alphan"),
            std::slice::from_ref(&dev_priv),
            &[],
            &profiles,
        );
        assert_eq!(down.state, "down");

        let routed =
            evaluate_client_vpn_status(None, std::slice::from_ref(&dev_priv), &tunnels, &[]);
        assert_eq!(routed.state, "routed");
        assert_eq!(routed.tunnel.as_deref(), Some("wg-alphan"));

        let unrouted = evaluate_client_vpn_status(None, std::slice::from_ref(&dev_priv), &[], &[]);
        assert_eq!(unrouted.state, "unrouted");
    }
}
