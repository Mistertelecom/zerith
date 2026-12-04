//! Ephemeral real-time device summary collector (SNMPv2c + read-only SSH/Telnet).
//!
//! Nothing here writes telemetry or interface/BGP metrics to disk. Data lives
//! only in RAM for the duration of the opened inventory inspection panel.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use zerith_providers::Cancel;

use super::{
    banner_requests_password, banner_requests_username, build_connect_command,
    classify_network_command, in_user_mode, load_client_profiles, login_user, ssh_needs_legacy,
    ClientProfile, DeviceEntry, DeviceTransport, NetCmdRisk, Vendor, LOGIN_EXPECT,
};
use crate::net_snmp::{SnmpV2Client, SnmpValue};
use crate::network::state::{extract_hostname_from_output, extract_os_from_output};
use crate::terminal::{self, OpenSpec};
use crate::{Exec, Host};

pub const DEFAULT_ZERITH_SNMP_RO_COMMUNITY: &str = "zerith*72";
const MAX_DISPLAY_INTERFACES: usize = 24;

/// RAM-only cache of the working read-only SNMP community for each composite device key.
static LIVE_SNMP_CACHE: OnceLock<Mutex<HashMap<String, (String, &'static str)>>> = OnceLock::new();

fn snmp_cache() -> &'static Mutex<HashMap<String, (String, &'static str)>> {
    LIVE_SNMP_CACHE.get_or_init(Default::default)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceLiveSummary {
    pub device_name: String,
    pub client: Option<String>,
    pub host: String,
    pub vendor: String,
    pub role: String,
    pub collected_ms: u64,
    /// `"snmp+ssh"` | `"snmp"` | `"ssh"` | `"unavailable"`
    pub source: String,
    pub snmp: LiveSnmpStatus,
    pub system: LiveSystemInfo,
    pub internet: LiveInternetCheck,
    pub uplinks: Vec<LiveUplink>,
    pub interfaces: Vec<LiveInterface>,
    pub total_interfaces: usize,
    pub up_interfaces: usize,
    pub bgp: Option<LiveBgpSummary>,
    pub alerts: Vec<LiveAlert>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveSnmpStatus {
    pub active: bool,
    /// `"vault"` | `"existing"` | `"zerith_default"` | `"public"` | `"unconfigured"` | `"jump_blocked"` | `"unreachable"`
    pub community_source: String,
    pub needs_setup: bool,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveSystemInfo {
    pub hostname: Option<String>,
    pub os: Option<String>,
    pub uptime: Option<String>,
    pub cpu_pct: Option<u8>,
    pub mem_pct: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveInternetCheck {
    pub reachable: Option<bool>,
    pub target: String,
    pub avg_rtt_ms: Option<f64>,
    pub min_rtt_ms: Option<f64>,
    pub max_rtt_ms: Option<f64>,
    pub loss_pct: Option<u8>,
    pub source: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveUplink {
    pub name: String,
    pub description: Option<String>,
    pub oper_up: bool,
    pub admin_up: bool,
    pub is_default_route: bool,
    pub gateway: Option<String>,
    pub ip: Option<String>,
    pub speed_mbps: Option<u64>,
    pub rx_mbps: Option<f64>,
    pub tx_mbps: Option<f64>,
    pub errors: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveInterface {
    pub name: String,
    pub description: Option<String>,
    pub admin_up: bool,
    pub oper_up: bool,
    pub ip: Option<String>,
    pub speed_mbps: Option<u64>,
    pub rx_mbps: Option<f64>,
    pub tx_mbps: Option<f64>,
    pub errors: u64,
    pub is_uplink: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveBgpSummary {
    pub local_as: Option<u32>,
    pub total_peers: usize,
    pub established_peers: usize,
    pub total_prefixes_received: u64,
    pub peers: Vec<LiveBgpPeer>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveBgpPeer {
    pub ip: String,
    pub remote_as: Option<u32>,
    pub state: String,
    pub established: bool,
    pub prefixes_received: Option<u64>,
    pub uptime: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveAlert {
    /// `"danger"` | `"warn"` | `"ok"`
    pub severity: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DefaultRouteEntry {
    pub gateway: Option<String>,
    pub interface: Option<String>,
    pub if_index: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RawInterface {
    pub if_index: Option<u32>,
    pub name: String,
    pub description: Option<String>,
    pub admin_up: bool,
    pub oper_up: bool,
    pub ip: Option<String>,
    pub speed_mbps: Option<u64>,
    pub rx_mbps: Option<f64>,
    pub tx_mbps: Option<f64>,
    pub errors: u64,
}

#[derive(Default)]
struct SnmpCollectResult {
    status: LiveSnmpStatus,
    system: LiveSystemInfo,
    interfaces: Vec<RawInterface>,
    default_routes: Vec<DefaultRouteEntry>,
    bgp: Option<LiveBgpSummary>,
    warnings: Vec<String>,
}

#[derive(Default)]
struct SshCollectResult {
    ran: bool,
    hostname: Option<String>,
    os: Option<String>,
    internet: Option<LiveInternetCheck>,
    interfaces: Vec<RawInterface>,
    default_routes: Vec<DefaultRouteEntry>,
    bgp: Option<LiveBgpSummary>,
    discovered_ro_community: Option<String>,
    snmp_checked_empty: bool,
    warnings: Vec<String>,
}

fn collect_device_live_single(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &Cancel,
) -> DeviceLiveSummary {
    let started = Instant::now();
    let has_jump = dev
        .jump_host
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());

    let (mut snmp_res, ssh_res) = std::thread::scope(|scope| {
        let h_snmp = scope.spawn(|| collect_via_snmp(dev, client_profile, None, cancel));
        let h_ssh = scope.spawn(|| collect_via_ssh(dev, client_profile, cwd, cancel));
        (
            h_snmp.join().unwrap_or_default(),
            h_ssh.join().unwrap_or_default(),
        )
    });

    // If SSH found an existing RO community and Track A had no working community yet
    // (direct UDP/161 path available, no jump_host), pull SNMP once in RAM to enrich speeds/CPU/errors.
    if !snmp_res.status.active && !has_jump && !cancel.is_cancelled() {
        if let Some(ref existing_comm) = ssh_res.discovered_ro_community {
            if let Ok(mut guard) = snmp_cache().lock() {
                guard.insert(dev.composite_key(), (existing_comm.clone(), "existing"));
            }
            let enriched = collect_via_snmp(
                dev,
                client_profile,
                Some((existing_comm.clone(), "existing")),
                cancel,
            );
            if enriched.status.active {
                snmp_res = enriched;
            }
        }
    }

    if !snmp_res.status.active {
        if has_jump {
            snmp_res.status = LiveSnmpStatus {
                active: false,
                community_source: "jump_blocked".into(),
                needs_setup: false,
                note: "SNMP UDP/161 direto indisponível atrás de jump_host; usando SSH somente leitura."
                    .into(),
            };
        } else if ssh_res.discovered_ro_community.is_some() {
            snmp_res.status = LiveSnmpStatus {
                active: false,
                community_source: "existing".into(),
                needs_setup: false,
                note:
                    "Comunidade SNMP RO já existente no roteador, mas UDP/161 não respondeu daqui."
                        .into(),
            };
        } else if ssh_res.snmp_checked_empty {
            snmp_res.status = LiveSnmpStatus {
                active: false,
                community_source: "unconfigured".into(),
                needs_setup: true,
                note: "Nenhuma comunidade SNMP RO ativa encontrada no equipamento.".into(),
            };
        } else if dev.snmp_community_ref.is_some()
            || client_profile
                .and_then(|c| c.snmp_community_ref.as_ref())
                .is_some()
        {
            snmp_res.status.needs_setup = false;
        }
    }

    synthesize_summary(dev, started.elapsed(), snmp_res, ssh_res)
}

/// Collects an ephemeral real-time operational summary for a single inventory device,
/// failing over across `fallback_access` paths when the primary endpoint is unreachable.
/// Nothing is persisted to disk; SNMP communities stay in RAM or the OS vault.
pub fn collect_device_live_summary(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &Cancel,
) -> DeviceLiveSummary {
    let candidates = dev.access_candidates();
    let mut first_summary: Option<DeviceLiveSummary> = None;
    for (idx, (fb_label, cand)) in candidates.into_iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        let mut summary = collect_device_live_single(&cand, client_profile, cwd, cancel);
        if summary.source != "unavailable" {
            if idx > 0 {
                let via = fb_label.unwrap_or_else(|| format!("{}:{}", cand.host, cand.port));
                summary.warnings.insert(
                    0,
                    format!(
                        "Primário {}:{} indisponível; resumo coletado via fallback {via}.",
                        dev.host, dev.port
                    ),
                );
            }
            return summary;
        }
        if first_summary.is_none() {
            first_summary = Some(summary);
        }
    }
    first_summary.unwrap_or_else(|| collect_device_live_single(dev, client_profile, cwd, cancel))
}

fn synthesize_summary(
    dev: &DeviceEntry,
    elapsed: Duration,
    snmp_res: SnmpCollectResult,
    mut ssh_res: SshCollectResult,
) -> DeviceLiveSummary {
    let snmp_ok = snmp_res.status.active;
    let ssh_ok = ssh_res.ran;
    let source = match (snmp_ok, ssh_ok) {
        (true, true) => "snmp+ssh",
        (true, false) => "snmp",
        (false, true) => "ssh",
        (false, false) => "unavailable",
    }
    .to_string();

    let mut system = snmp_res.system;
    if system.hostname.is_none() {
        system.hostname = ssh_res.hostname.take();
    }
    if system.os.is_none() {
        system.os = ssh_res.os.take();
    }

    let internet = ssh_res.internet.take().unwrap_or_else(|| {
        let note = if dev.transport == DeviceTransport::Serial {
            "Teste de internet a partir do equipamento não executa via porta serial."
        } else {
            "Sem sessão SSH/Telnet ativa para disparar ping do equipamento para a internet."
        };
        LiveInternetCheck {
            reachable: None,
            target: "1.1.1.1".into(),
            avg_rtt_ms: None,
            min_rtt_ms: None,
            max_rtt_ms: None,
            loss_pct: None,
            source: "unavailable".into(),
            note: Some(note.into()),
        }
    });

    let merged_ifaces = merge_interfaces(snmp_res.interfaces, ssh_res.interfaces);
    let mut default_routes = snmp_res.default_routes;
    for r in ssh_res.default_routes {
        let dup = default_routes
            .iter()
            .any(|e| e.gateway == r.gateway && e.interface == r.interface);
        if !dup {
            default_routes.push(r);
        }
    }

    let bgp = merge_bgp(ssh_res.bgp, snmp_res.bgp);

    let (uplinks, interfaces) =
        classify_uplinks_and_interfaces(&merged_ifaces, &default_routes, bgp.as_ref());

    let total_interfaces = merged_ifaces.len();
    let up_interfaces = merged_ifaces.iter().filter(|i| i.oper_up).count();

    let alerts = build_alerts(&uplinks, &interfaces, &internet, bgp.as_ref(), &system);

    let mut warnings = snmp_res.warnings;
    warnings.extend(ssh_res.warnings);

    DeviceLiveSummary {
        device_name: dev.name.clone(),
        client: dev.client.clone(),
        host: dev.host.clone(),
        vendor: dev.vendor.as_str().to_string(),
        role: dev.role.as_str().to_string(),
        collected_ms: elapsed.as_millis() as u64,
        source,
        snmp: snmp_res.status,
        system,
        internet,
        uplinks,
        interfaces,
        total_interfaces,
        up_interfaces,
        bgp,
        alerts,
        warnings,
    }
}

#[derive(Default)]
struct SnmpIfTmp {
    descr: String,
    name: String,
    alias: String,
    admin: Option<i64>,
    oper: Option<i64>,
    speed: Option<u64>,
    in_err: u64,
    out_err: u64,
    hc_in: Option<u64>,
    hc_out: Option<u64>,
    ip: Option<String>,
}

fn pick_snmp_if_name(r: &SnmpIfTmp) -> String {
    let n = r.name.trim();
    if !n.is_empty() {
        return n.to_string();
    }
    r.descr.trim().to_string()
}

fn collect_via_snmp(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    override_comm: Option<(String, &'static str)>,
    cancel: &Cancel,
) -> SnmpCollectResult {
    let mut res = SnmpCollectResult::default();
    if dev.transport == DeviceTransport::Serial || dev.host.trim().is_empty() {
        res.status = LiveSnmpStatus {
            active: false,
            community_source: "unreachable".into(),
            needs_setup: false,
            note: "Dispositivo serial ou sem IP cadastrado.".into(),
        };
        return res;
    }
    if dev
        .jump_host
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        res.status.community_source = "jump_blocked".into();
        return res;
    }

    let host_binding = Host::default();
    let deadline = Instant::now() + Duration::from_secs(7);
    let exec = Exec {
        cancel,
        deadline,
        timeout: Duration::from_secs(7),
        host: &host_binding,
    };

    let mut candidates: Vec<(String, &'static str)> = Vec::new();
    let mut push_cand = |c: String, label: &'static str| {
        let trimmed = c.trim().to_string();
        if !trimmed.is_empty() && !candidates.iter().any(|(x, _)| x == &trimmed) {
            candidates.push((trimmed, label));
        }
    };

    if let Some((c, lbl)) = override_comm {
        push_cand(c, lbl);
    } else {
        if let Some(ref sref) = dev.snmp_community_ref {
            if let Ok(secret) = zerith_core::secrets::get_secret(sref) {
                push_cand(secret, "vault");
            }
        }
        if let Some(sref) = client_profile.and_then(|c| c.snmp_community_ref.as_ref()) {
            if let Ok(secret) = zerith_core::secrets::get_secret(sref) {
                push_cand(secret, "vault");
            }
        }
        if let Ok(guard) = snmp_cache().lock() {
            if let Some((cached, lbl)) = guard.get(&dev.composite_key()).cloned() {
                push_cand(cached, lbl);
            }
        }
        push_cand(DEFAULT_ZERITH_SNMP_RO_COMMUNITY.into(), "zerith_default");
        push_cand("public".into(), "public");
    }

    let probe_oids = [
        vec![1, 3, 6, 1, 2, 1, 1, 1, 0], // sysDescr
        vec![1, 3, 6, 1, 2, 1, 1, 3, 0], // sysUpTime
        vec![1, 3, 6, 1, 2, 1, 1, 5, 0], // sysName
    ];

    type SnmpProbeHit = (
        SnmpV2Client,
        String,
        &'static str,
        Vec<(Vec<u32>, SnmpValue)>,
    );
    let mut matched: Option<SnmpProbeHit> = None;
    for (comm, lbl) in candidates {
        if cancel.is_cancelled() || Instant::now() >= deadline {
            break;
        }
        if let Ok(mut client) = SnmpV2Client::connect(
            dev.host.trim(),
            161,
            comm.clone(),
            Duration::from_millis(650),
        ) {
            if let Ok(vbs) = client.probe_get(&probe_oids, &exec) {
                if !vbs.is_empty() {
                    matched = Some((client, comm, lbl, vbs));
                    break;
                }
            }
        }
    }

    let Some((_, comm, lbl, sys_vbs)) = matched else {
        res.status = LiveSnmpStatus {
            active: false,
            community_source: "unreachable".into(),
            needs_setup: false,
            note: "SNMPv2c não respondeu nas comunidades padrão/cofre.".into(),
        };
        return res;
    };

    if let Ok(mut guard) = snmp_cache().lock() {
        guard.insert(dev.composite_key(), (comm.clone(), lbl));
    }

    for (oid, val) in &sys_vbs {
        if oid.starts_with(&[1, 3, 6, 1, 2, 1, 1, 1]) {
            res.system.os = clean_sys_descr(&val.as_display());
        } else if oid.starts_with(&[1, 3, 6, 1, 2, 1, 1, 3]) {
            if let SnmpValue::TimeTicks(t) = val {
                res.system.uptime = Some(format_short_uptime(*t));
            }
        } else if oid.starts_with(&[1, 3, 6, 1, 2, 1, 1, 5]) {
            let hn = val.as_display().trim().to_string();
            if !hn.is_empty() {
                res.system.hostname = Some(hn);
            }
        }
    }

    let Ok(mut client) =
        SnmpV2Client::connect(dev.host.trim(), 161, comm, Duration::from_millis(950))
    else {
        return res;
    };

    let mut if_map: BTreeMap<u32, SnmpIfTmp> = BTreeMap::new();
    let walks: &[(&[u32], u8)] = &[
        (&[1, 3, 6, 1, 2, 1, 2, 2, 1, 2], 1),       // ifDescr
        (&[1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 1], 2),   // ifName
        (&[1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 18], 3),  // ifAlias
        (&[1, 3, 6, 1, 2, 1, 2, 2, 1, 7], 4),       // ifAdminStatus
        (&[1, 3, 6, 1, 2, 1, 2, 2, 1, 8], 5),       // ifOperStatus
        (&[1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 15], 6),  // ifHighSpeed
        (&[1, 3, 6, 1, 2, 1, 2, 2, 1, 14], 7),      // ifInErrors
        (&[1, 3, 6, 1, 2, 1, 2, 2, 1, 20], 8),      // ifOutErrors
        (&[1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 6], 9),   // ifHCInOctets
        (&[1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 10], 10), // ifHCOutOctets
    ];

    for (base, kind) in walks {
        if cancel.is_cancelled() || Instant::now() >= deadline {
            break;
        }
        if let Ok(vbs) = client.bulkwalk(base, 20, 256, &exec) {
            for (oid, val) in vbs {
                let Some(&idx) = oid.last() else { continue };
                let row = if_map.entry(idx).or_default();
                match kind {
                    1 => row.descr = val.as_display(),
                    2 => row.name = val.as_display(),
                    3 => row.alias = val.as_display(),
                    4 => row.admin = val.as_i64(),
                    5 => row.oper = val.as_i64(),
                    6 => row.speed = val.as_u64(),
                    7 => row.in_err = val.as_u64().unwrap_or(0),
                    8 => row.out_err = val.as_u64().unwrap_or(0),
                    9 => row.hc_in = val.as_u64(),
                    10 => row.hc_out = val.as_u64(),
                    _ => {}
                }
            }
        }
    }

    // IPv4 addresses mapped to ifIndex: ipAdEntIfIndex (1.3.6.1.2.1.4.20.1.2.<a.b.c.d>)
    if !cancel.is_cancelled() && Instant::now() < deadline {
        if let Ok(vbs) = client.bulkwalk(&[1, 3, 6, 1, 2, 1, 4, 20, 1, 2], 20, 128, &exec) {
            for (oid, val) in vbs {
                if oid.len() >= 14 {
                    if let Some(if_idx) = val.as_u64().and_then(|v| u32::try_from(v).ok()) {
                        let ip = format!(
                            "{}.{}.{}.{}",
                            oid[oid.len() - 4],
                            oid[oid.len() - 3],
                            oid[oid.len() - 2],
                            oid[oid.len() - 1]
                        );
                        if let Some(row) = if_map.get_mut(&if_idx) {
                            if row.ip.is_none() {
                                row.ip = Some(ip);
                            }
                        }
                    }
                }
            }
        }
    }

    // Default route (0.0.0.0) lookup via RFC1213 ipRouteTable & IP-FORWARD-MIB ipCidrRouteTable
    if !cancel.is_cancelled() && Instant::now() < deadline {
        if let Ok(vbs) = client.get(
            &[
                vec![1, 3, 6, 1, 2, 1, 4, 21, 1, 2, 0, 0, 0, 0], // ipRouteIfIndex.0.0.0.0
                vec![1, 3, 6, 1, 2, 1, 4, 21, 1, 7, 0, 0, 0, 0], // ipRouteNextHop.0.0.0.0
            ],
            &exec,
        ) {
            let mut r_idx = None;
            let mut r_gw = None;
            for (oid, val) in vbs {
                if oid.starts_with(&[1, 3, 6, 1, 2, 1, 4, 21, 1, 2]) {
                    r_idx = val.as_u64().and_then(|v| u32::try_from(v).ok());
                } else if oid.starts_with(&[1, 3, 6, 1, 2, 1, 4, 21, 1, 7]) {
                    let s = val.as_display();
                    if s != "0.0.0.0" && !s.contains("noSuch") {
                        r_gw = Some(s);
                    }
                }
            }
            if r_idx.is_some() || r_gw.is_some() {
                let if_name = r_idx
                    .and_then(|idx| if_map.get(&idx))
                    .map(pick_snmp_if_name)
                    .filter(|s| !s.is_empty());
                res.default_routes.push(DefaultRouteEntry {
                    gateway: r_gw,
                    interface: if_name,
                    if_index: r_idx,
                });
            }
        }
        // Check ECMP default routes via ipCidrRouteIfIndex.0.0.0.0.0.0.0.0
        if let Ok(vbs) = client.bulkwalk(
            &[1, 3, 6, 1, 2, 1, 4, 24, 4, 1, 5, 0, 0, 0, 0, 0, 0, 0, 0],
            16,
            16,
            &exec,
        ) {
            for (oid, val) in vbs {
                if oid.len() >= 24 {
                    let gw = format!(
                        "{}.{}.{}.{}",
                        oid[oid.len() - 4],
                        oid[oid.len() - 3],
                        oid[oid.len() - 2],
                        oid[oid.len() - 1]
                    );
                    let if_idx = val.as_u64().and_then(|v| u32::try_from(v).ok());
                    let if_name = if_idx
                        .and_then(|idx| if_map.get(&idx))
                        .map(pick_snmp_if_name)
                        .filter(|s| !s.is_empty());
                    if gw != "0.0.0.0" || if_idx.is_some() {
                        res.default_routes.push(DefaultRouteEntry {
                            gateway: (gw != "0.0.0.0").then_some(gw),
                            interface: if_name,
                            if_index: if_idx,
                        });
                    }
                }
            }
        }
    }

    // BGP4-MIB peers + vendor prefix counters
    if !cancel.is_cancelled() && Instant::now() < deadline {
        let bgp_local = client
            .bulkwalk(&[1, 3, 6, 1, 2, 1, 15, 2], 4, 8, &exec)
            .unwrap_or_default();
        let bgp_peers_vbs = client
            .bulkwalk(&[1, 3, 6, 1, 2, 1, 15, 3, 1], 20, 256, &exec)
            .unwrap_or_default();
        if !bgp_peers_vbs.is_empty() {
            let mut merged_bgp_vbs = bgp_local;
            merged_bgp_vbs.extend(bgp_peers_vbs);
            let mut parsed_bgp = parse_snmp_bgp(&merged_bgp_vbs);

            // Optional vendor prefix counts ONLY when BGP peers actually exist
            if let Some(ref mut summary) = parsed_bgp {
                let mut pfx_by_ip = HashMap::new();
                for base in &[
                    &[1u32, 3, 6, 1, 4, 1, 9, 9, 187, 1, 2, 8, 1, 1][..], // Cisco cbgpPeer2AcceptedPrefixes
                    &[1u32, 3, 6, 1, 4, 1, 9, 9, 187, 1, 2, 4, 1, 1][..], // Cisco cbgpPeerAcceptedPrefixes
                    &[1u32, 3, 6, 1, 4, 1, 2011, 5, 25, 177, 1, 1, 3, 1, 1][..], // Huawei hwBgpPeerPrefixRcvCounter
                    &[1u32, 3, 6, 1, 4, 1, 2636, 5, 1, 1, 2, 6, 2, 1, 7][..], // Juniper jnxBgpM2PrefixInPrefixesAccepted
                ] {
                    if cancel.is_cancelled() || Instant::now() >= deadline {
                        break;
                    }
                    if let Ok(vbs) = client.bulkwalk(base, 20, 128, &exec) {
                        extract_vendor_bgp_prefixes(&vbs, &mut pfx_by_ip);
                        if !pfx_by_ip.is_empty() {
                            break;
                        }
                    }
                }
                for peer in &mut summary.peers {
                    if peer.prefixes_received.is_none() {
                        peer.prefixes_received = pfx_by_ip.get(&peer.ip).copied();
                    }
                }
                summary.total_prefixes_received = summary
                    .peers
                    .iter()
                    .filter_map(|p| p.prefixes_received)
                    .sum();
            }
            res.bgp = parsed_bgp;
        }
    }

    // CPU and memory (capped at 48 varbinds)
    if !cancel.is_cancelled() && Instant::now() < deadline {
        res.system.cpu_pct = probe_snmp_cpu(&mut client, &exec);
        res.system.mem_pct = probe_snmp_mem(&mut client, &exec);
    }

    // Quick 450ms live traffic delta GET on up to 10 active physical/uplink interfaces with HC counters
    let sample_indices: Vec<u32> = if_map
        .iter()
        .filter(|(_, r)| r.oper == Some(1) && (r.hc_in.is_some() || r.hc_out.is_some()))
        .take(10)
        .map(|(idx, _)| *idx)
        .collect();
    let mut rates: HashMap<u32, (Option<f64>, Option<f64>)> = HashMap::new();
    if !sample_indices.is_empty() && !cancel.is_cancelled() && Instant::now() < deadline {
        let mut t1_map: HashMap<u32, (u64, u64)> = HashMap::new();
        for &idx in &sample_indices {
            if let Some(r) = if_map.get(&idx) {
                if let (Some(i), Some(o)) = (r.hc_in, r.hc_out) {
                    t1_map.insert(idx, (i, o));
                }
            }
        }
        if !t1_map.is_empty() {
            let mut oids = Vec::with_capacity(t1_map.len() * 2);
            for &idx in t1_map.keys() {
                oids.push(vec![1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 6, idx]);
                oids.push(vec![1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 10, idx]);
            }
            let t0 = Instant::now();
            std::thread::sleep(Duration::from_millis(450));
            if !cancel.is_cancelled() {
                if let Ok(vbs) = client.get(&oids, &exec) {
                    let dt = t0.elapsed().as_secs_f64().max(0.2);
                    for (oid, val) in vbs {
                        let Some(&idx) = oid.last() else { continue };
                        let Some(now_v) = val.as_u64() else { continue };
                        let Some(&(prev_in, prev_out)) = t1_map.get(&idx) else {
                            continue;
                        };
                        let entry = rates.entry(idx).or_insert((None, None));
                        if oid.starts_with(&[1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 6]) {
                            let mbps =
                                ((now_v.saturating_sub(prev_in) as f64) * 8.0) / (dt * 1_000_000.0);
                            entry.0 = Some((mbps * 100.0).round() / 100.0);
                        } else if oid.starts_with(&[1, 3, 6, 1, 2, 1, 31, 1, 1, 1, 10]) {
                            let mbps = ((now_v.saturating_sub(prev_out) as f64) * 8.0)
                                / (dt * 1_000_000.0);
                            entry.1 = Some((mbps * 100.0).round() / 100.0);
                        }
                    }
                }
            }
        }
    }

    for (idx, r) in if_map {
        let name = pick_snmp_if_name(&r);
        if name.is_empty() {
            continue;
        }
        let desc = r.alias.trim().to_string();
        let (rx_mbps, tx_mbps) = rates.get(&idx).copied().unwrap_or((None, None));
        res.interfaces.push(RawInterface {
            if_index: Some(idx),
            name,
            description: (!desc.is_empty()).then_some(desc),
            admin_up: r.admin.unwrap_or(1) == 1,
            oper_up: r.oper == Some(1),
            ip: r.ip,
            speed_mbps: r.speed.filter(|&s| s > 0),
            rx_mbps,
            tx_mbps,
            errors: r.in_err.saturating_add(r.out_err),
        });
    }

    let note = match lbl {
        "vault" => "SNMPv2c ativo via comunidade segura do cofre.",
        "existing" => "SNMPv2c ativo reaproveitando comunidade RO existente no equipamento.",
        "zerith_default" => "SNMPv2c ativo usando comunidade somente-leitura zerith*72.",
        _ => "SNMPv2c ativo com comunidade somente-leitura.",
    };
    res.status = LiveSnmpStatus {
        active: true,
        community_source: lbl.to_string(),
        needs_setup: false,
        note: note.into(),
    };
    res
}

fn clean_sys_descr(raw: &str) -> Option<String> {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .trim();
    if line.is_empty() || line.contains("noSuch") {
        return None;
    }
    let trimmed: String = line.chars().take(120).collect();
    Some(trimmed)
}

fn format_short_uptime(ticks: u32) -> String {
    let secs = ticks / 100;
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours:02}h {mins:02}m")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else {
        format!("{mins}m {}s", secs % 60)
    }
}

fn probe_snmp_cpu(client: &mut SnmpV2Client, exec: &Exec<'_>) -> Option<u8> {
    for base in &[
        &[1u32, 3, 6, 1, 4, 1, 9, 9, 109, 1, 1, 1, 1, 6][..], // Cisco cpmCPUTotal5secRev
        &[1u32, 3, 6, 1, 2, 1, 25, 3, 3, 1, 2][..],           // HOST-RESOURCES hrProcessorLoad
        &[1u32, 3, 6, 1, 4, 1, 14988, 1, 1, 3, 14][..],       // MikroTik mtxrHlProcessorLoad
    ] {
        if let Ok(vbs) = client.bulkwalk(base, 16, 32, exec) {
            let vals: Vec<u64> = vbs
                .into_iter()
                .filter_map(|(_, v)| v.as_u64())
                .filter(|&v| v <= 100)
                .collect();
            if !vals.is_empty() {
                let avg = vals.iter().sum::<u64>() / vals.len() as u64;
                return Some(avg.min(100) as u8);
            }
        }
    }
    None
}

fn probe_snmp_mem(client: &mut SnmpV2Client, exec: &Exec<'_>) -> Option<u8> {
    // 1) Cisco cempMemPoolHCUsed / HCFree (average across first 8 pools)
    if let (Ok(used_vbs), Ok(free_vbs)) = (
        client.bulkwalk(&[1, 3, 6, 1, 4, 1, 9, 9, 221, 1, 1, 1, 1, 18], 8, 16, exec),
        client.bulkwalk(&[1, 3, 6, 1, 4, 1, 9, 9, 221, 1, 1, 1, 1, 20], 8, 16, exec),
    ) {
        if !used_vbs.is_empty() && !free_vbs.is_empty() {
            let used: u64 = used_vbs.iter().filter_map(|(_, v)| v.as_u64()).sum();
            let free: u64 = free_vbs.iter().filter_map(|(_, v)| v.as_u64()).sum();
            let total = used.saturating_add(free);
            if let Some(pct) = used.saturating_mul(100).checked_div(total) {
                return Some(pct.min(100) as u8);
            }
        }
    }

    // 2) HOST-RESOURCES hrStorageTable (RAM pool type .1.3.6.1.2.1.25.2.1.2)
    if let Ok(vbs) = client.bulkwalk(&[1, 3, 6, 1, 2, 1, 25, 2, 3, 1], 24, 48, exec) {
        #[derive(Default)]
        struct Stor {
            is_ram: bool,
            size: u64,
            used: u64,
        }
        let mut pools: BTreeMap<u32, Stor> = BTreeMap::new();
        for (oid, val) in vbs {
            if oid.len() >= 12 {
                let col = oid[10];
                let idx = oid[11];
                let entry = pools.entry(idx).or_default();
                match col {
                    2 => {
                        if let SnmpValue::Oid(ref o) = val {
                            entry.is_ram = o == &[1, 3, 6, 1, 2, 1, 25, 2, 1, 2];
                        }
                    }
                    5 => entry.size = val.as_u64().unwrap_or(0),
                    6 => entry.used = val.as_u64().unwrap_or(0),
                    _ => {}
                }
            }
        }
        for p in pools.values() {
            if p.is_ram {
                if let Some(pct) = p.used.min(p.size).saturating_mul(100).checked_div(p.size) {
                    return Some(pct.min(100) as u8);
                }
            }
        }
    }
    None
}

fn parse_snmp_bgp(vbs: &[(Vec<u32>, SnmpValue)]) -> Option<LiveBgpSummary> {
    let mut local_as: Option<u32> = None;
    #[derive(Default)]
    struct RawPeer {
        state_num: Option<i64>,
        remote_as: Option<u32>,
        est_secs: Option<u64>,
    }
    let mut peers_map: BTreeMap<String, RawPeer> = BTreeMap::new();
    for (oid, val) in vbs {
        if oid.starts_with(&[1, 3, 6, 1, 2, 1, 15, 2]) {
            local_as = val.as_u64().and_then(|v| u32::try_from(v).ok());
            continue;
        }
        if oid.len() >= 15 && oid.starts_with(&[1, 3, 6, 1, 2, 1, 15, 3, 1]) {
            let col = oid[9];
            let peer_ip = format!(
                "{}.{}.{}.{}",
                oid[oid.len() - 4],
                oid[oid.len() - 3],
                oid[oid.len() - 2],
                oid[oid.len() - 1]
            );
            let entry = peers_map.entry(peer_ip).or_default();
            match col {
                2 => entry.state_num = val.as_i64(),
                9 => entry.remote_as = val.as_u64().and_then(|v| u32::try_from(v).ok()),
                16 => entry.est_secs = val.as_u64(),
                _ => {}
            }
        }
    }
    if peers_map.is_empty() {
        return None;
    }
    let mut peers = Vec::with_capacity(peers_map.len());
    for (ip, p) in peers_map {
        let state = match p.state_num {
            Some(1) => "Idle",
            Some(2) => "Connect",
            Some(3) => "Active",
            Some(4) => "OpenSent",
            Some(5) => "OpenConfirm",
            Some(6) => "Established",
            _ => "Unknown",
        }
        .to_string();
        let established = p.state_num == Some(6);
        let uptime = p
            .est_secs
            .map(|s| format_short_uptime((s as u32).saturating_mul(100)));
        peers.push(LiveBgpPeer {
            ip,
            remote_as: p.remote_as,
            state,
            established,
            prefixes_received: None,
            uptime,
            description: None,
        });
    }
    let total_peers = peers.len();
    let established_peers = peers.iter().filter(|p| p.established).count();
    Some(LiveBgpSummary {
        local_as,
        total_peers,
        established_peers,
        total_prefixes_received: 0,
        peers,
    })
}

fn extract_vendor_bgp_prefixes(vbs: &[(Vec<u32>, SnmpValue)], out: &mut HashMap<String, u64>) {
    for (oid, val) in vbs {
        let Some(cnt) = val.as_u64() else {
            continue;
        };
        if oid.len() < 4 {
            continue;
        }
        // Heuristic: find 4-octet IPv4 suffix inside vendor prefix OIDs (handles AFI/SAFI trailing arcs).
        // First check standard trailing 4 arcs, then preceding 4 arcs for cbgpPeer2 (IP + AFI + SAFI = +2).
        let candidates = [
            oid.len().checked_sub(4).map(|s| &oid[s..s + 4]),
            oid.len().checked_sub(6).map(|s| &oid[s..s + 4]),
            oid.len().checked_sub(7).map(|s| &oid[s..s + 4]),
        ];
        for cand in candidates.into_iter().flatten() {
            if cand.iter().all(|&o| o <= 255) && !(cand[0] == 0 && cand[1] == 0) && cand[0] >= 1 {
                let ip = format!("{}.{}.{}.{}", cand[0], cand[1], cand[2], cand[3]);
                let entry = out.entry(ip).or_insert(0);
                *entry = entry.saturating_add(cnt);
                break;
            }
        }
    }
}

// --- Track B: Ephemeral Safe Read-Only SSH / Telnet Collector ---------------

struct EphemeralSessionGuard(Option<String>);

impl Drop for EphemeralSessionGuard {
    fn drop(&mut self) {
        if let Some(id) = self.0.take() {
            let _ = terminal::close_terminal(&id);
        }
    }
}

struct VendorCmdSpec {
    ping_cmd: &'static str,
    if_cmd: &'static str,
    if_desc_cmd: Option<&'static str>,
    route_cmd: &'static str,
    bgp_cmd: Option<&'static str>,
    snmp_cmd: Option<&'static str>,
}

fn vendor_live_commands(vendor: Vendor) -> VendorCmdSpec {
    match vendor {
        Vendor::CiscoIos | Vendor::CiscoIosXe => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1 repeat 3 timeout 1",
            if_cmd: "show ip interface brief",
            if_desc_cmd: Some("show interfaces description"),
            route_cmd: "show ip route 0.0.0.0 0.0.0.0",
            bgp_cmd: Some("show ip bgp summary"),
            snmp_cmd: Some("show snmp community"),
        },
        Vendor::CiscoNxos => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1 count 3 timeout 1",
            if_cmd: "show interface brief",
            if_desc_cmd: Some("show interface description"),
            route_cmd: "show ip route 0.0.0.0/0",
            bgp_cmd: Some("show bgp ipv4 unicast summary"),
            snmp_cmd: Some("show snmp community"),
        },
        Vendor::CiscoXr => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1 repeat 3 timeout 1",
            if_cmd: "show ipv4 interface brief",
            if_desc_cmd: Some("show interfaces description"),
            route_cmd: "show route 0.0.0.0/0",
            bgp_cmd: Some("show bgp summary"),
            snmp_cmd: Some("show running-config snmp-server community"),
        },
        Vendor::MikrotikRouterOs => VendorCmdSpec {
            ping_cmd: "/ping 1.1.1.1 count=3 interval=300ms",
            if_cmd: "/interface print terse without-paging",
            if_desc_cmd: Some("/ip address print terse without-paging"),
            route_cmd: "/ip route print where dst-address=0.0.0.0/0 without-paging",
            bgp_cmd: Some("/routing bgp session print without-paging"),
            snmp_cmd: Some("/snmp community print without-paging"),
        },
        Vendor::HuaweiVrp | Vendor::HuaweiOlt => VendorCmdSpec {
            ping_cmd: "ping -c 3 -t 1000 1.1.1.1",
            if_cmd: "display interface brief",
            if_desc_cmd: None,
            route_cmd: "display ip routing-table 0.0.0.0 0",
            bgp_cmd: (vendor == Vendor::HuaweiVrp).then_some("display bgp peer"),
            snmp_cmd: Some("display snmp-agent community read"),
        },
        Vendor::JuniperJunos => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1 count 3 rapid",
            if_cmd: "show interfaces terse",
            if_desc_cmd: None,
            route_cmd: "show route 0.0.0.0/0",
            bgp_cmd: Some("show bgp summary"),
            snmp_cmd: Some("show configuration snmp"),
        },
        Vendor::VyOS => VendorCmdSpec {
            ping_cmd: "ping -c 3 -W 1 1.1.1.1",
            if_cmd: "show interfaces",
            if_desc_cmd: None,
            route_cmd: "show ip route 0.0.0.0/0",
            bgp_cmd: Some("show ip bgp summary"),
            snmp_cmd: Some("show configuration commands | match snmp"),
        },
        Vendor::AristaEos => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1 repeat 3 timeout 1",
            if_cmd: "show ip interface brief",
            if_desc_cmd: Some("show interfaces status"),
            route_cmd: "show ip route 0.0.0.0/0",
            bgp_cmd: Some("show ip bgp summary"),
            snmp_cmd: Some("show snmp community"),
        },
        Vendor::Datacom | Vendor::DatacomDmos | Vendor::DatacomDmswitch => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1",
            if_cmd: "show interface status",
            if_desc_cmd: None,
            route_cmd: "show ip route 0.0.0.0/0",
            bgp_cmd: Some("show bgp summary"),
            snmp_cmd: Some("show running-config snmp"),
        },
        Vendor::FortinetFortiOs => VendorCmdSpec {
            ping_cmd: "execute ping 1.1.1.1",
            if_cmd: "get system interface physical",
            if_desc_cmd: None,
            route_cmd: "get router info routing-table static",
            bgp_cmd: Some("get router info bgp summary"),
            snmp_cmd: Some("show system snmp community"),
        },
        Vendor::Linux | Vendor::Proxmox => VendorCmdSpec {
            ping_cmd: "ping -c 3 -W 1 1.1.1.1",
            if_cmd: "ip -br addr",
            if_desc_cmd: None,
            route_cmd: "ip route",
            bgp_cmd: (vendor == Vendor::Linux).then_some("vtysh -c \"show bgp summary\""),
            snmp_cmd: Some("cat /etc/snmp/snmpd.conf"),
        },
        Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi => VendorCmdSpec {
            ping_cmd: "ping -c 3 -W 1 1.1.1.1",
            if_cmd: "ip -br addr",
            if_desc_cmd: Some("mca-status"),
            route_cmd: "ip route",
            bgp_cmd: None,
            snmp_cmd: None,
        },
        Vendor::ZteOlt
        | Vendor::FiberHomeOlt
        | Vendor::ParksOlt
        | Vendor::VsolOlt
        | Vendor::Generic => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1",
            if_cmd: "show interface brief",
            if_desc_cmd: None,
            route_cmd: "show ip route",
            bgp_cmd: None,
            snmp_cmd: Some("show snmp community"),
        },
    }
}

fn tcp_reachable_quickly(host: &str, port: u16, timeout: Duration) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, timeout).is_ok() {
            return true;
        }
    }
    false
}

fn collect_via_ssh(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &Cancel,
) -> SshCollectResult {
    let mut res = SshCollectResult::default();
    if dev.transport == DeviceTransport::Serial || dev.host.trim().is_empty() {
        return res;
    }

    let mut work_dev = dev.clone();
    let has_jump = work_dev
        .jump_host
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if !has_jump {
        let eff_port = if work_dev.port == 0 {
            match work_dev.transport {
                DeviceTransport::Telnet => 23,
                _ => 22,
            }
        } else {
            work_dev.port
        };
        if !tcp_reachable_quickly(work_dev.host.trim(), eff_port, Duration::from_millis(1800)) {
            res.warnings.push(format!(
                "{}:{} não respondeu TCP em 1.8s.",
                work_dev.host.trim(),
                eff_port
            ));
            return res;
        }
    }
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let client_profiles = match client_profile {
        Some(p) => vec![p.clone()],
        None => load_client_profiles(cwd, Some(&root)).unwrap_or_default(),
    };

    let client_secret_ref = work_dev
        .client
        .as_deref()
        .and_then(|c| {
            client_profiles
                .iter()
                .find(|p| p.name.trim().eq_ignore_ascii_case(c))
        })
        .and_then(|p| p.secret_ref.clone())
        .filter(|s| !s.trim().is_empty());

    let mut secrets = Vec::new();
    let password = work_dev
        .secret_ref
        .as_deref()
        .and_then(|s| zerith_core::secrets::get_secret(s).ok())
        .or_else(|| {
            client_secret_ref
                .as_deref()
                .and_then(|s| zerith_core::secrets::get_secret(s).ok())
        });
    if let Some(ref pw) = password {
        zerith_core::secrets::remember_known(pw);
        secrets.push(pw.clone());
    }
    let enable_password = work_dev
        .enable_secret_ref
        .as_deref()
        .and_then(|s| zerith_core::secrets::get_secret(s).ok());
    if let Some(ref epw) = enable_password {
        zerith_core::secrets::remember_known(epw);
        secrets.push(epw.clone());
    }

    let open_timeout = Duration::from_secs(if has_jump { 12 } else { 6 });
    let total_budget = Duration::from_secs(if has_jump { 24 } else { 16 });
    let host_binding = Host::default();
    let deadline = Instant::now() + total_budget;
    let exec = Exec {
        cancel,
        deadline,
        timeout: total_budget,
        host: &host_binding,
    };

    let re = Regex::new(LOGIN_EXPECT).ok();
    let mut open_cmd = match build_connect_command(&work_dev) {
        Ok(c) => c,
        Err(e) => {
            res.warnings.push(format!("SSH live: {e}"));
            return res;
        }
    };

    let open_ephemeral = |cmd: &str, d: &DeviceEntry, sec: Vec<String>| {
        terminal::open_with_meta(
            OpenSpec {
                command: cmd,
                cwd,
                expect: re.as_ref(),
                timeout_dur: open_timeout,
                auto_page: true,
                secrets: sec,
                vendor: Some(d.vendor.as_str().into()),
                device: Some(d.display_qualified_name()),
                host: Some(d.host.clone()),
                role: Some(d.role.as_str().into()),
                client: d.client.clone(),
                vpn: d.vpn.clone(),
                transport: Some(d.transport.as_str().into()),
                login_key: None,
                ephemeral: true,
            },
            &exec,
        )
    };

    let Ok((mut id, mut banner, mut alive)) = open_ephemeral(&open_cmd, &work_dev, secrets.clone())
    else {
        return res;
    };
    let mut guard = EphemeralSessionGuard(Some(id.clone()));

    if !alive
        && work_dev.transport == DeviceTransport::Ssh
        && !work_dev.legacy_ssh
        && ssh_needs_legacy(&banner)
    {
        guard = EphemeralSessionGuard(None);
        work_dev.legacy_ssh = true;
        if let Ok(legacy_cmd) = build_connect_command(&work_dev) {
            open_cmd = legacy_cmd;
            if let Ok((new_id, new_banner, new_alive)) =
                open_ephemeral(&open_cmd, &work_dev, secrets.clone())
            {
                id = new_id;
                banner = new_banner;
                alive = new_alive;
                guard = EphemeralSessionGuard(Some(id.clone()));
            }
        }
    }

    if alive && banner_requests_username(&banner) && !work_dev.user.trim().is_empty() {
        if let Ok((after_u, u_alive)) = terminal::send_session_command(
            "live_summary",
            &id,
            Some(&login_user(&work_dev, work_dev.user.trim())),
            None,
            true,
            re.as_ref(),
            Duration::from_secs(4),
            true,
            &exec,
        ) {
            alive = u_alive;
            banner.push('\n');
            banner.push_str(&after_u);
        }
    }

    if alive && banner_requests_password(&banner) && password.is_some() {
        if let Ok((after_pw, pw_alive)) = terminal::send_session_command(
            "live_summary",
            &id,
            None,
            password.clone(),
            true,
            None,
            Duration::from_secs(4),
            true,
            &exec,
        ) {
            alive = pw_alive;
            banner.push('\n');
            banner.push_str(&after_pw);
        }
    }

    let logged_in =
        alive && !banner_requests_username(&banner) && !banner_requests_password(&banner);
    if !logged_in {
        let mut detail = banner
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .to_string();
        for sec in &secrets {
            if !sec.is_empty() {
                detail = detail.replace(sec, "***");
            }
        }
        if detail.chars().count() > 120 {
            detail = detail.chars().take(117).collect::<String>() + "...";
        }
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(" Última linha: \"{detail}\"")
        };
        res.warnings.push(format!(
            "Sessão SSH/Telnet não autenticou para o resumo ao vivo (verifique cofre/chave/salto).{suffix}"
        ));
        return res;
    }

    res.ran = true;
    res.hostname = extract_hostname_from_output(&banner, work_dev.vendor);
    res.os = extract_os_from_output(&banner, None);

    if work_dev.vendor.profile().end_marker.is_none() {
        if let Ok(Some(prompt)) = terminal::learn_prompt(&id, &exec) {
            if in_user_mode(work_dev.vendor, &prompt) {
                let wanted = enable_password.is_some()
                    || !matches!(work_dev.vendor, Vendor::HuaweiVrp | Vendor::Generic);
                if let (true, Some(en_cmd)) = (wanted, work_dev.vendor.profile().enable) {
                    if let Ok((out, still)) = terminal::send_session_command(
                        "live_summary",
                        &id,
                        Some(en_cmd),
                        None,
                        true,
                        re.as_ref(),
                        Duration::from_secs(4),
                        true,
                        &exec,
                    ) {
                        alive = still;
                        if alive && banner_requests_password(&out) {
                            if let Some(epw) = enable_password {
                                if let Ok((_, st2)) = terminal::send_session_command(
                                    "live_summary",
                                    &id,
                                    None,
                                    Some(epw),
                                    true,
                                    re.as_ref(),
                                    Duration::from_secs(4),
                                    true,
                                    &exec,
                                ) {
                                    alive = st2;
                                }
                            } else {
                                let _ = terminal::interrupt_terminal(&id);
                            }
                        }
                    }
                }
            }
        }
    }

    if alive {
        if let Some(pg) = work_dev.vendor.disable_paging_cmd() {
            if let Ok((_, pg_alive)) = terminal::send_session_command(
                "live_summary",
                &id,
                Some(pg),
                None,
                true,
                None,
                Duration::from_secs(3),
                true,
                &exec,
            ) {
                alive = pg_alive;
            }
        }
    }

    if !alive {
        return res;
    }

    let spec = vendor_live_commands(work_dev.vendor);
    let mut run_ro = |cmd: &str, secs: u64| -> Option<String> {
        if !alive || cancel.is_cancelled() || Instant::now() >= deadline {
            return None;
        }
        if classify_network_command(work_dev.vendor, cmd) != NetCmdRisk::ReadOnly {
            return None;
        }
        let prepared = super::prepare_network_command(work_dev.vendor, cmd)
            .map(|(c, _)| c)
            .unwrap_or_else(|_| cmd.to_string());
        let Ok((out, still)) = terminal::send_session_command(
            "live_summary",
            &id,
            Some(&prepared),
            None,
            true,
            None,
            Duration::from_secs(secs),
            true,
            &exec,
        ) else {
            return None;
        };
        if !still {
            alive = false;
        }
        if out.contains(terminal::UNSYNCED_NOTE) {
            let _ = terminal::interrupt_terminal(&id);
        }
        Some(out)
    };

    // 1. Interfaces & descriptions/IPs (fast essential state first)
    let if_out = run_ro(spec.if_cmd, 4).unwrap_or_default();
    let desc_out = spec
        .if_desc_cmd
        .and_then(|c| run_ro(c, 4))
        .unwrap_or_default();
    if !if_out.is_empty() || !desc_out.is_empty() {
        res.interfaces = parse_interfaces(work_dev.vendor, &if_out, &desc_out);
    }

    // 2. Default routes (0.0.0.0/0 uplinks)
    if let Some(route_out) = run_ro(spec.route_cmd, 3) {
        res.default_routes = parse_default_routes(work_dev.vendor, &route_out);
    }

    // 3. BGP summary + received prefixes (if supported)
    if let Some(bgp_cmd) = spec.bgp_cmd {
        if let Some(bgp_out) = run_ro(bgp_cmd, 4) {
            res.bgp = parse_bgp_summary(work_dev.vendor, &bgp_out);
        }
    }

    // 4. Inspect existing read-only SNMP communities without mutating anything
    if let Some(snmp_cmd) = spec.snmp_cmd {
        if let Some(snmp_out) = run_ro(snmp_cmd, 3) {
            if let Some(comm) = extract_existing_ro_community(work_dev.vendor, &snmp_out) {
                res.discovered_ro_community = Some(comm);
            } else if !has_cli_error_text(&snmp_out) {
                res.snmp_checked_empty = true;
            }
        }
    }

    // 5. Internet latency from the router itself (`1.1.1.1`) last so slow pings
    //    cannot exhaust the budget before interfaces/uplinks/BGP are collected.
    if let Some(ping_out) = run_ro(spec.ping_cmd, 4) {
        if let Some(inet) = parse_router_ping(work_dev.vendor, &ping_out) {
            res.internet = Some(inet);
        }
    }

    drop(guard);
    res
}

fn has_cli_error_text(out: &str) -> bool {
    let low = out.to_ascii_lowercase();
    low.contains("% invalid input")
        || low.contains("syntax error")
        || low.contains("unrecognized command")
        || low.contains("no such file")
}

// --- Multi-Vendor Live Parsers ----------------------------------------------

pub(crate) fn parse_router_ping(_vendor: Vendor, output: &str) -> Option<LiveInternetCheck> {
    if output.trim().is_empty() {
        return None;
    }

    // 1) Cisco IOS/IOS-XE/XR/Arista:
    // "Success rate is 100 percent (3/3), round-trip min/avg/max = 4/5/6 ms"
    // or "Success rate is 0 percent (0/3)"
    if let Ok(re_cisco) = Regex::new(
        r"(?i)Success rate is (\d+)\s*percent\s*\((\d+)/(\d+)\)(?:.*?min/avg/max\s*=\s*(\d+(?:\.\d+)?)/(\d+(?:\.\d+)?)/(\d+(?:\.\d+)?)\s*ms)?",
    ) {
        if let Some(c) = re_cisco.captures(output) {
            let pct = c
                .get(1)
                .and_then(|m| m.as_str().parse::<u8>().ok())
                .unwrap_or(0);
            let rx = c
                .get(2)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .unwrap_or(0);
            let min_v = c.get(4).and_then(|m| m.as_str().parse::<f64>().ok());
            let avg_v = c.get(5).and_then(|m| m.as_str().parse::<f64>().ok());
            let max_v = c.get(6).and_then(|m| m.as_str().parse::<f64>().ok());
            let loss = 100u8.saturating_sub(pct.min(100));
            return Some(LiveInternetCheck {
                reachable: Some(rx > 0),
                target: "1.1.1.1".into(),
                avg_rtt_ms: avg_v,
                min_rtt_ms: min_v,
                max_rtt_ms: max_v,
                loss_pct: Some(loss),
                source: "router-ping".into(),
                note: (rx == 0)
                    .then(|| "Sem resposta ICMP do destino a partir do roteador.".into()),
            });
        }
    }

    // 2) MikroTik RouterOS summary line:
    // "sent=3 received=3 packet-loss=0% min-rtt=8ms avg-rtt=9ms max-rtt=11ms"
    // or fallback counting seq lines with "time=12ms" / "timeout"
    if output.contains("sent=") && output.contains("received=") {
        let re_sent = Regex::new(r"sent=(\d+)\s+received=(\d+)\s+packet-loss=(\d+)%").ok()?;
        let re_rtt = Regex::new(
            r"min-rtt=(\d+(?:\.\d+)?)ms\s+avg-rtt=(\d+(?:\.\d+)?)ms\s+max-rtt=(\d+(?:\.\d+)?)ms",
        )
        .ok();
        if let Some(c) = re_sent.captures(output) {
            let rx = c[2].parse::<u32>().unwrap_or(0);
            let loss = c[3].parse::<u8>().unwrap_or(100);
            let (min_v, avg_v, max_v) = re_rtt
                .and_then(|r| r.captures(output))
                .map(|rc| {
                    (
                        rc[1].parse::<f64>().ok(),
                        rc[2].parse::<f64>().ok(),
                        rc[3].parse::<f64>().ok(),
                    )
                })
                .unwrap_or((None, None, None));
            return Some(LiveInternetCheck {
                reachable: Some(rx > 0),
                target: "1.1.1.1".into(),
                avg_rtt_ms: avg_v,
                min_rtt_ms: min_v,
                max_rtt_ms: max_v,
                loss_pct: Some(loss.min(100)),
                source: "router-ping".into(),
                note: (rx == 0).then(|| "100% de perda de pacotes a partir do MikroTik.".into()),
            });
        }
    }

    // 3) Huawei / Linux / VyOS / JunOS / NX-OS / FortiOS:
    // "3 packets transmitted, 3 received, 0% packet loss"
    // "3 packet(s) transmitted, 3 packet(s) received, 0.00% packet loss"
    if let Ok(re_std) = Regex::new(
        r"(?i)(\d+)\s+packet(?:\(s\)|s)? transmitted,\s*(\d+)(?:\s+packets?)?(?:\(s\))?\s+received,\s*(\d+(?:\.\d+)?)%\s+packet loss",
    ) {
        if let Some(c) = re_std.captures(output) {
            let rx = c[2].parse::<u32>().unwrap_or(0);
            let loss = c[3]
                .parse::<f64>()
                .map(|f| f.round().clamp(0.0, 100.0) as u8)
                .unwrap_or(100);
            let re_rtt = Regex::new(
                r"(?:min/avg/max(?:/(?:mdev|stddev))?|round-trip min/avg/max)\s*=\s*(\d+(?:\.\d+)?)/(\d+(?:\.\d+)?)/(\d+(?:\.\d+)?)\s*ms",
            )
            .ok();
            let (min_v, avg_v, max_v) = re_rtt
                .and_then(|r| r.captures(output))
                .map(|rc| {
                    (
                        rc[1].parse::<f64>().ok(),
                        rc[2].parse::<f64>().ok(),
                        rc[3].parse::<f64>().ok(),
                    )
                })
                .unwrap_or((None, None, None));
            return Some(LiveInternetCheck {
                reachable: Some(rx > 0),
                target: "1.1.1.1".into(),
                avg_rtt_ms: avg_v,
                min_rtt_ms: min_v,
                max_rtt_ms: max_v,
                loss_pct: Some(loss),
                source: "router-ping".into(),
                note: (rx == 0)
                    .then(|| "Sem resposta para 1.1.1.1 a partir do equipamento.".into()),
            });
        }
    }

    None
}

pub(crate) fn parse_interfaces(
    vendor: Vendor,
    primary: &str,
    secondary: &str,
) -> Vec<RawInterface> {
    let mut map: BTreeMap<String, RawInterface> = BTreeMap::new();
    let mut upsert = |iface: RawInterface| {
        if iface.name.trim().is_empty() {
            return;
        }
        let key = normalize_iface_key(&iface.name);
        match map.get_mut(&key) {
            Some(existing) => {
                if existing.ip.is_none() {
                    existing.ip = iface.ip;
                }
                if existing.description.is_none() {
                    existing.description = iface.description;
                }
                existing.oper_up = existing.oper_up || iface.oper_up;
                existing.admin_up = existing.admin_up || iface.admin_up;
            }
            None => {
                map.insert(key, iface);
            }
        }
    };

    match vendor {
        Vendor::MikrotikRouterOs => {
            // `/interface print terse without-paging`: " 0 R  name=ether1-WAN1 type=ether ..."
            for line in primary.lines() {
                let l = line.trim();
                if let Some(name) = extract_kv_value(l, "name=") {
                    let prefix_flags = l.split("name=").next().unwrap_or("");
                    let disabled = prefix_flags.contains('X');
                    let running = prefix_flags.contains('R');
                    let comment = extract_kv_value(l, "comment=");
                    upsert(RawInterface {
                        name,
                        description: comment,
                        admin_up: !disabled,
                        oper_up: running && !disabled,
                        ..Default::default()
                    });
                }
            }
            // `/ip address print terse without-paging`: " 0   address=187.10.0.2/30 ... interface=ether1-WAN1"
            for line in secondary.lines() {
                let l = line.trim();
                if let (Some(addr), Some(iface)) = (
                    extract_kv_value(l, "address="),
                    extract_kv_value(l, "interface="),
                ) {
                    upsert(RawInterface {
                        name: iface,
                        ip: Some(addr),
                        admin_up: true,
                        oper_up: !l.starts_with('X') && !l.contains(" X "),
                        ..Default::default()
                    });
                }
            }
        }
        Vendor::Linux | Vendor::Proxmox | Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi => {
            // `ip -br addr`: "eth0   UP   192.168.1.2/24 ..."
            for line in primary.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 && matches!(parts[1], "UP" | "DOWN" | "UNKNOWN") {
                    let name = parts[0].split('@').next().unwrap_or(parts[0]).to_string();
                    let oper = parts[1] == "UP";
                    let ip = parts
                        .get(2)
                        .filter(|s| s.contains('.') && !s.starts_with("127."))
                        .map(|s| (*s).to_string());
                    upsert(RawInterface {
                        name,
                        admin_up: oper,
                        oper_up: oper,
                        ip,
                        ..Default::default()
                    });
                }
            }
        }
        Vendor::JuniperJunos => {
            // `show interfaces terse`: "ge-0/0/0   up   up   inet   198.51.100.2/30"
            for line in primary.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 3
                    && matches!(parts[1], "up" | "down")
                    && matches!(parts[2], "up" | "down")
                {
                    let base_name = parts[0].split('.').next().unwrap_or(parts[0]).to_string();
                    let ip = (parts.len() >= 5 && parts[3] == "inet").then(|| parts[4].to_string());
                    upsert(RawInterface {
                        name: parts[0].to_string(),
                        description: (base_name != parts[0]).then_some(format!("unit {base_name}")),
                        admin_up: parts[1] == "up",
                        oper_up: parts[2] == "up",
                        ip,
                        ..Default::default()
                    });
                }
            }
        }
        Vendor::HuaweiVrp | Vendor::HuaweiOlt => {
            // `display interface brief`:
            // "GigabitEthernet0/0/1       up     up      0.01%  0.01%     0     0"
            for line in primary.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 3 {
                    let admin_s = parts[1].to_ascii_lowercase();
                    let oper_s = parts[2].to_ascii_lowercase();
                    let valid_st = |s: &str| {
                        matches!(
                            s,
                            "up" | "down" | "*down" | "adm" | "(s)" | "up(s)" | "down(s)"
                        )
                    };
                    if valid_st(&admin_s)
                        && valid_st(&oper_s)
                        && !parts[0].eq_ignore_ascii_case("Interface")
                    {
                        upsert(RawInterface {
                            name: parts[0].to_string(),
                            admin_up: !admin_s.contains("down"),
                            oper_up: oper_s.starts_with("up"),
                            ..Default::default()
                        });
                    }
                }
            }
        }
        _ => {
            // Cisco IOS / IOS-XE / NX-OS / XR / Arista / Datacom / VyOS:
            // Primary: "GigabitEthernet0/0/0  187.10.0.2  YES NVRAM  up                    up"
            // or VX/NX: "Eth1/1   1   eth   trunk   up   none   10G(D) --"
            for line in primary.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty()
                    || trimmed.starts_with("Interface")
                    || trimmed.starts_with("Port ")
                    || trimmed.starts_with("---")
                {
                    continue;
                }
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() < 4 {
                    continue;
                }
                let lower_last = parts[parts.len() - 1].to_ascii_lowercase();
                let lower_prev = parts[parts.len() - 2].to_ascii_lowercase();
                if matches!(lower_last.as_str(), "up" | "down")
                    && (matches!(lower_prev.as_str(), "up" | "down")
                        || trimmed
                            .to_ascii_lowercase()
                            .contains("administratively down"))
                {
                    let name = parts[0].to_string();
                    let ip = (parts[1].contains('.') && parts[1] != "unassigned")
                        .then(|| parts[1].to_string());
                    let admin_down = trimmed
                        .to_ascii_lowercase()
                        .contains("administratively down");
                    upsert(RawInterface {
                        name,
                        ip,
                        admin_up: !admin_down,
                        oper_up: lower_last == "up" && !admin_down,
                        ..Default::default()
                    });
                } else if trimmed.contains(" connected")
                    || trimmed.contains(" notconnect")
                    || trimmed.contains(" disabled")
                    || (parts.len() >= 5
                        && matches!(parts[4].to_ascii_lowercase().as_str(), "up" | "down"))
                {
                    // Arista / Datacom / NX-OS brief
                    let low = trimmed.to_ascii_lowercase();
                    let oper = low.contains(" connected")
                        || parts.iter().any(|p| p.eq_ignore_ascii_case("up"));
                    let admin = !low.contains("disabled") && !low.contains("adm down");
                    upsert(RawInterface {
                        name: parts[0].to_string(),
                        admin_up: admin,
                        oper_up: oper && admin,
                        ..Default::default()
                    });
                }
            }

            // Secondary (`show interfaces description`): "Gi0/0/0   up   up   LINK VIVO FIBRA"
            for line in secondary.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 4
                    && matches!(
                        parts[1].to_ascii_lowercase().as_str(),
                        "up" | "down" | "admin"
                    )
                {
                    let offset = if parts[1].eq_ignore_ascii_case("admin")
                        && parts.get(2) == Some(&"down")
                    {
                        4
                    } else {
                        3
                    };
                    if parts.len() > offset {
                        let desc = parts[offset..].join(" ");
                        let key = normalize_iface_key(parts[0]);
                        if let Some(existing) = map.get_mut(&key) {
                            existing.description = Some(desc);
                        }
                    }
                }
            }
        }
    }

    map.into_values().collect()
}

fn extract_kv_value(line: &str, key: &str) -> Option<String> {
    let idx = line.find(key)?;
    let rest = &line[idx + key.len()..];
    let val = if let Some(stripped) = rest.strip_prefix('"') {
        stripped.split('"').next().unwrap_or("")
    } else {
        rest.split_whitespace().next().unwrap_or("")
    };
    let clean = val.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

fn normalize_iface_key(name: &str) -> String {
    let low = name.trim().to_ascii_lowercase();
    if let Some(rest) = low.strip_prefix("gigabitethernet") {
        return format!("gi{rest}");
    }
    if let Some(rest) = low.strip_prefix("tengigabitethernet") {
        return format!("te{rest}");
    }
    if let Some(rest) = low.strip_prefix("fastethernet") {
        return format!("fa{rest}");
    }
    if let Some(rest) = low.strip_prefix("port-channel") {
        return format!("po{rest}");
    }
    if let Some(rest) = low.strip_prefix("loopback") {
        return format!("lo{rest}");
    }
    low
}

pub(crate) fn parse_default_routes(_vendor: Vendor, output: &str) -> Vec<DefaultRouteEntry> {
    let mut routes: Vec<DefaultRouteEntry> = Vec::new();
    let re_via = Regex::new(r"(?i)(?:via|next-hop|to|from)\s+(\d{1,3}(?:\.\d{1,3}){3})").ok();
    let re_gw_kv = Regex::new(r"(?i)gateway=([^\s,]+)").ok();
    let re_iface = Regex::new(r"(?i)(?:dev|via\s+\S+,?\s*|interface=)\s*([A-Za-z0-9_./:-]+)").ok();

    for line in output.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let low = l.to_ascii_lowercase();
        let is_nexthop_line = low.starts_with("nexthop ");
        let mentions_default = l.contains("0.0.0.0")
            || low.starts_with("default ")
            || l.contains('*')
            || is_nexthop_line;
        if !mentions_default {
            continue;
        }
        if is_nexthop_line {
            let mut toks = l.split_whitespace();
            let _ = toks.next(); // "nexthop"
            let gw = toks
                .next()
                .map(|t| t.trim_end_matches(',').to_string())
                .filter(|t| {
                    t.split('.').count() == 4 && t.split('.').all(|p| p.parse::<u8>().is_ok())
                });
            let iface = toks
                .next()
                .filter(|w| !w.starts_with('(') && w.parse::<std::net::Ipv4Addr>().is_err())
                .map(str::to_string);
            if let Some(gw_ip) = gw {
                if let Some(existing) = routes
                    .iter_mut()
                    .find(|r| r.gateway.as_deref() == Some(gw_ip.as_str()) && r.interface.is_none())
                {
                    existing.interface = iface;
                } else {
                    routes.push(DefaultRouteEntry {
                        gateway: Some(gw_ip),
                        interface: iface,
                        if_index: None,
                    });
                }
            }
            continue;
        }
        // Cisco: "*   187.10.0.1, from 187.10.0.1, via GigabitEthernet0/0/0"
        // or Huawei: "0.0.0.0/0   Static  60   0   RD   187.10.0.1   GigabitEthernet0/0/1"
        // or Linux: "default via 192.168.1.1 dev eth0 proto static"
        // or MikroTik: "0 A S dst-address=0.0.0.0/0 gateway=187.10.0.1 ... interface=ether1"
        if let Some(gw) = re_gw_kv
            .as_ref()
            .and_then(|r| r.captures(l))
            .map(|c| c[1].to_string())
        {
            let iface = extract_kv_value(l, "interface=");
            routes.push(DefaultRouteEntry {
                gateway: Some(gw),
                interface: iface,
                if_index: None,
            });
            continue;
        }
        let gw = re_via
            .as_ref()
            .and_then(|r| r.captures(l))
            .map(|c| c[1].to_string())
            .or_else(|| {
                // Bare "* 187.10.0.1" or Huawei column IP not equal to 0.0.0.0
                l.split_whitespace()
                    .find(|tok| {
                        let clean = tok.trim_end_matches(',');
                        clean.contains('.')
                            && !clean.starts_with("0.0.0.0")
                            && clean.split('.').all(|p| p.parse::<u8>().is_ok())
                    })
                    .map(|t| t.trim_end_matches(',').to_string())
            });
        let iface = if low.contains(" dev ") {
            l.split(" dev ")
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .map(str::to_string)
        } else if low.contains(", via ") {
            l.split(", via ")
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .map(str::to_string)
        } else if l.contains("Gigabit")
            || l.contains("TenGig")
            || l.contains("XGig")
            || l.contains("Eth")
            || l.contains("Vlan")
        {
            l.split_whitespace()
                .rev()
                .find(|w| {
                    w.contains('/')
                        || w.starts_with("Eth")
                        || w.starts_with("Gi")
                        || w.starts_with("Te")
                        || w.starts_with("Vlan")
                })
                .map(str::to_string)
        } else {
            re_iface
                .as_ref()
                .and_then(|r| r.captures(l))
                .map(|c| c[1].to_string())
                .filter(|w| !w.parse::<std::net::Ipv4Addr>().is_ok())
        };
        if gw.is_some() || iface.is_some() {
            routes.push(DefaultRouteEntry {
                gateway: gw,
                interface: iface,
                if_index: None,
            });
        }
    }
    routes
}

pub(crate) fn parse_bgp_summary(vendor: Vendor, output: &str) -> Option<LiveBgpSummary> {
    let low = output.to_ascii_lowercase();
    if output.trim().is_empty()
        || low.contains("bgp not active")
        || low.contains("no bgp instances")
        || low.contains("bgp is not running")
        || low.contains("invalid input")
    {
        return None;
    }

    let mut local_as: Option<u32> = None;
    if let Ok(re_as) = Regex::new(r"(?i)(?:local AS(?: number)?|our AS)\s*(?:is|:)?\s*(\d+)") {
        if let Some(c) = re_as.captures(output) {
            local_as = c[1].parse::<u32>().ok();
        }
    }

    let mut peers = Vec::new();
    match vendor {
        Vendor::MikrotikRouterOs => {
            // ROS v6/v7 print lines:
            // "0 E name=\"peer-vivo\" remote.address=200.1.1.1 remote.as=26599 ... prefix-count=910000"
            // or v6: "0 E name=\"ptt\" instance=default remote-address=187.16.216.253 remote-as=26162 ... state=established prefix-count=240000"
            for line in output.lines() {
                let l = line.trim();
                let ip = extract_kv_value(l, "remote.address=")
                    .or_else(|| extract_kv_value(l, "remote-address="));
                let Some(ip) = ip else { continue };
                let remote_as = extract_kv_value(l, "remote.as=")
                    .or_else(|| extract_kv_value(l, "remote-as="))
                    .and_then(|s| s.parse::<u32>().ok());
                let state = extract_kv_value(l, "state=").unwrap_or_else(|| {
                    let flags = l.split("name=").next().unwrap_or("");
                    if flags.contains('E') {
                        "Established".into()
                    } else {
                        "Active/Idle".into()
                    }
                });
                let established = state.eq_ignore_ascii_case("established")
                    || l.split("name=").next().is_some_and(|f| f.contains('E'));
                let pfx = extract_kv_value(l, "prefix-count=").and_then(|s| s.parse::<u64>().ok());
                let uptime = extract_kv_value(l, "uptime=");
                let name = extract_kv_value(l, "name=");
                peers.push(LiveBgpPeer {
                    ip,
                    remote_as,
                    state: if established {
                        "Established".into()
                    } else {
                        state
                    },
                    established,
                    prefixes_received: pfx,
                    uptime,
                    description: name,
                });
            }
        }
        Vendor::HuaweiVrp => {
            // Huawei `display bgp peer`:
            // " 10.1.1.2     4  65001   1234  1200   0  00:12:34  Established  145000"
            for line in output.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 8 && parts[0].parse::<std::net::Ipv4Addr>().is_ok() {
                    let remote_as = parts[2].parse::<u32>().ok();
                    let uptime = Some(parts[parts.len() - 3].to_string());
                    let state_raw = parts[parts.len() - 2];
                    let pfx = parts[parts.len() - 1].parse::<u64>().ok();
                    let established = state_raw.eq_ignore_ascii_case("established");
                    peers.push(LiveBgpPeer {
                        ip: parts[0].to_string(),
                        remote_as,
                        state: state_raw.to_string(),
                        established,
                        prefixes_received: pfx,
                        uptime,
                        description: None,
                    });
                }
            }
        }
        _ => {
            // Cisco / Arista / VyOS / FRR / JunOS / Datacom standard BGP summary table:
            // "200.1.1.1   4   26599  12345  12000  999  0  0  3d12h   925000"
            // or Down:
            // "200.2.2.2   4   28100  0      0      0    0  0  never   Idle" (or Active / (Admin))
            for line in output.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 9 && parts[0].parse::<std::net::Ipv4Addr>().is_ok() {
                    let remote_as = parts[2].parse::<u32>().ok();
                    let last_tok = parts[parts.len() - 1];
                    let uptime = parts.get(parts.len() - 2).map(|s| (*s).to_string());
                    let (established, state, pfx) = if let Ok(n) = last_tok.parse::<u64>() {
                        (true, "Established".to_string(), Some(n))
                    } else if let Ok(n) = parts[parts.len() - 2].parse::<u64>() {
                        // JunOS format sometimes prints PfxRcv/Accepted before description or state
                        (true, "Established".to_string(), Some(n))
                    } else {
                        (false, last_tok.to_string(), None)
                    };
                    peers.push(LiveBgpPeer {
                        ip: parts[0].to_string(),
                        remote_as,
                        state,
                        established,
                        prefixes_received: pfx,
                        uptime,
                        description: None,
                    });
                }
            }
        }
    }

    if peers.is_empty() {
        return None;
    }
    let total_peers = peers.len();
    let established_peers = peers.iter().filter(|p| p.established).count();
    let total_prefixes_received = peers.iter().filter_map(|p| p.prefixes_received).sum();
    Some(LiveBgpSummary {
        local_as,
        total_peers,
        established_peers,
        total_prefixes_received,
        peers,
    })
}

/// Extracts an existing **read-only** SNMP community from vendor CLI output.
/// Strictly rejects Read-Write (`RW` / `write-access=yes`) communities.
pub(crate) fn extract_existing_ro_community(vendor: Vendor, output: &str) -> Option<String> {
    if output.trim().is_empty() {
        return None;
    }

    match vendor {
        Vendor::CiscoIos | Vendor::CiscoIosXe | Vendor::CiscoNxos | Vendor::AristaEos => {
            // `show snmp community`:
            // "Community name: minha_ro"
            // "Community access: READ_ONLY" (must NOT be READ_WRITE)
            let mut cur_name: Option<String> = None;
            for line in output.lines() {
                let l = line.trim();
                let low = l.to_ascii_lowercase();
                if let Some(idx) = low.find("community name:") {
                    let name = l[idx + "community name:".len()..].trim();
                    cur_name = (!name.is_empty()).then(|| name.to_string());
                } else if let Some(idx) = low.find("community access:") {
                    let acc = l[idx + "community access:".len()..]
                        .trim()
                        .to_ascii_lowercase();
                    if acc.contains("read_only") || acc == "ro" || acc == "read-only" {
                        if let Some(name) = cur_name.take() {
                            return Some(name);
                        }
                    } else {
                        cur_name = None;
                    }
                } else if low.starts_with("snmp-server community ") {
                    if let Some(name) = parse_ro_after_keyword(l, "snmp-server community ") {
                        return Some(name);
                    }
                }
            }
            // Table style on NX-OS/Arista: "public      ro      default"
            for line in output.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2
                    && (parts[1].eq_ignore_ascii_case("ro")
                        || parts[1].eq_ignore_ascii_case("read-only"))
                    && !parts[0].eq_ignore_ascii_case("community")
                {
                    return Some(parts[0].to_string());
                }
            }
        }
        Vendor::MikrotikRouterOs => {
            // `/snmp community print without-paging`:
            // " 0 * name=\"public\" addresses=::/0 security=none read-access=yes write-access=no"
            for line in output.lines() {
                let l = line.trim();
                if let Some(name) = extract_kv_value(l, "name=") {
                    let has_read = !l.contains("read-access=no");
                    let no_write = !l.contains("write-access=yes");
                    if has_read && no_write {
                        return Some(name);
                    }
                }
            }
        }
        Vendor::HuaweiVrp | Vendor::HuaweiOlt => {
            // `display snmp-agent community read`
            for line in output.lines() {
                let l = line.trim();
                let low = l.to_ascii_lowercase();
                if low.contains("write") {
                    continue;
                }
                if let Some(idx) = low.find("community name:") {
                    let n = l[idx + "community name:".len()..].trim();
                    if !n.is_empty() && !n.starts_with('*') {
                        return Some(n.to_string());
                    }
                }
            }
        }
        Vendor::JuniperJunos
        | Vendor::VyOS
        | Vendor::CiscoXr
        | Vendor::Datacom
        | Vendor::DatacomDmos
        | Vendor::DatacomDmswitch => {
            for line in output.lines() {
                let l = line.trim();
                let low = l.to_ascii_lowercase();
                if low.contains("read-only")
                    || low.contains("authorization ro")
                    || low.ends_with(" ro")
                    || low.contains(" ro ")
                {
                    for prefix in &[
                        "set service snmp community ",
                        "set snmp community ",
                        "snmp-server community ",
                        "community ",
                    ] {
                        if let Some(pos) = low.find(prefix) {
                            let rest = l[pos + prefix.len()..].trim();
                            let tok = rest
                                .split_whitespace()
                                .next()
                                .unwrap_or("")
                                .trim_matches(['"', ';']);
                            if !tok.is_empty() {
                                return Some(tok.to_string());
                            }
                        }
                    }
                }
            }
        }
        Vendor::Linux | Vendor::Proxmox => {
            // `/etc/snmp/snmpd.conf`: "rocommunity my_ro 10.0.0.0/8"
            for line in output.lines() {
                let l = line.trim();
                if l.starts_with('#') || l.is_empty() {
                    continue;
                }
                let parts: Vec<&str> = l.split_whitespace().collect();
                if parts.len() >= 2 && matches!(parts[0], "rocommunity" | "rocommunity6") {
                    return Some(parts[1].to_string());
                }
            }
        }
        Vendor::FortinetFortiOs => {
            let mut cur_name: Option<String> = None;
            let mut ro_ok = false;
            for line in output.lines() {
                let l = line.trim();
                if let Some(rest) = l.strip_prefix("set name ") {
                    cur_name = Some(rest.trim_matches('"').to_string());
                    ro_ok = true;
                } else if l.contains("set events") || l.starts_with("next") {
                    if ro_ok {
                        if let Some(n) = cur_name.take() {
                            return Some(n);
                        }
                    }
                    cur_name = None;
                    ro_ok = false;
                }
            }
        }
        _ => {
            for line in output.lines() {
                if let Some(n) = parse_ro_after_keyword(line.trim(), "snmp-server community ") {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn parse_ro_after_keyword(line: &str, prefix: &str) -> Option<String> {
    let low = line.to_ascii_lowercase();
    let idx = low.find(prefix)?;
    let rest = line[idx + prefix.len()..].trim();
    let mut parts = rest.split_whitespace();
    let comm = parts.next()?.trim_matches('"');
    let mode = parts.next()?.to_ascii_lowercase();
    if matches!(mode.as_str(), "ro" | "read-only" | "readonly") && !comm.is_empty() {
        Some(comm.to_string())
    } else {
        None
    }
}

// --- Synthesis & Prioritization ---------------------------------------------

fn merge_interfaces(snmp: Vec<RawInterface>, ssh: Vec<RawInterface>) -> Vec<RawInterface> {
    if snmp.is_empty() {
        return ssh;
    }
    if ssh.is_empty() {
        return snmp;
    }
    let mut ssh_by_key: HashMap<String, RawInterface> = ssh
        .into_iter()
        .map(|i| (normalize_iface_key(&i.name), i))
        .collect();
    let mut out = Vec::with_capacity(snmp.len() + ssh_by_key.len());
    for mut s in snmp {
        let key = normalize_iface_key(&s.name);
        if let Some(sh) = ssh_by_key.remove(&key) {
            if s.description.is_none() {
                s.description = sh.description;
            }
            if s.ip.is_none() {
                s.ip = sh.ip;
            }
            s.oper_up = s.oper_up || sh.oper_up;
        }
        out.push(s);
    }
    for (_, rem) in ssh_by_key {
        out.push(rem);
    }
    out
}

fn merge_bgp(ssh: Option<LiveBgpSummary>, snmp: Option<LiveBgpSummary>) -> Option<LiveBgpSummary> {
    match (ssh, snmp) {
        (Some(mut s), Some(n)) => {
            if s.local_as.is_none() {
                s.local_as = n.local_as;
            }
            for peer in &mut s.peers {
                if let Some(np) = n.peers.iter().find(|p| p.ip == peer.ip) {
                    if peer.prefixes_received.is_none() {
                        peer.prefixes_received = np.prefixes_received;
                    }
                    if peer.uptime.is_none() {
                        peer.uptime = np.uptime.clone();
                    }
                }
            }
            s.total_prefixes_received = s.peers.iter().filter_map(|p| p.prefixes_received).sum();
            sort_bgp_peers(&mut s.peers);
            Some(s)
        }
        (Some(mut s), None) => {
            sort_bgp_peers(&mut s.peers);
            Some(s)
        }
        (None, Some(mut n)) => {
            sort_bgp_peers(&mut n.peers);
            Some(n)
        }
        (None, None) => None,
    }
}

fn sort_bgp_peers(peers: &mut [LiveBgpPeer]) {
    peers.sort_by(|a, b| {
        a.established
            .cmp(&b.established)
            .then_with(|| a.ip.cmp(&b.ip))
    });
}

fn is_uplink_keyword(text: &str) -> bool {
    const UPLINK_WORDS: &[&str] = &[
        "wan",
        "link",
        "uplink",
        "isp",
        "transit",
        "transito",
        "bgp",
        "operadora",
        "ptt",
        "ix",
        "vivo",
        "claro",
        "embratel",
        "algar",
        "lumen",
        "oi",
        "tim",
        "pppoe",
        "internet",
        "gw",
        "borda",
        "ebgp",
    ];
    let low = text.to_ascii_lowercase();
    UPLINK_WORDS.iter().any(|w| {
        low.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == *w)
    })
}

fn is_noise_interface(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low == "lo"
        || low.starts_with("lo0")
        || low.starts_with("null")
        || low.contains("docker")
        || low.starts_with("veth")
        || low.starts_with("br-")
        || low.starts_with("dummy")
}

fn classify_uplinks_and_interfaces(
    raw: &[RawInterface],
    default_routes: &[DefaultRouteEntry],
    _bgp: Option<&LiveBgpSummary>,
) -> (Vec<LiveUplink>, Vec<LiveInterface>) {
    let mut uplinks = Vec::new();
    let mut uplink_keys: HashSet<String> = HashSet::new();

    for iface in raw {
        if is_noise_interface(&iface.name) {
            continue;
        }
        let key = normalize_iface_key(&iface.name);
        let route_match = default_routes.iter().find(|r| {
            r.if_index.is_some() && r.if_index == iface.if_index
                || r.interface
                    .as_deref()
                    .is_some_and(|rn| normalize_iface_key(rn) == key)
        });
        let keyword_match = is_uplink_keyword(&iface.name)
            || iface.description.as_deref().is_some_and(is_uplink_keyword);

        if route_match.is_some() || keyword_match {
            uplink_keys.insert(key);
            let reason = if route_match.is_some() && keyword_match {
                "Rota padrão + descrição de link"
            } else if route_match.is_some() {
                "Rota padrão (0.0.0.0/0)"
            } else {
                "Identificada como link/WAN"
            }
            .to_string();
            uplinks.push(LiveUplink {
                name: iface.name.clone(),
                description: iface.description.clone(),
                oper_up: iface.oper_up,
                admin_up: iface.admin_up,
                is_default_route: route_match.is_some(),
                gateway: route_match.and_then(|r| r.gateway.clone()),
                ip: iface.ip.clone(),
                speed_mbps: iface.speed_mbps,
                rx_mbps: iface.rx_mbps,
                tx_mbps: iface.tx_mbps,
                errors: iface.errors,
                reason,
            });
        }
    }

    // Sort uplinks: DOWN first (problem!), then default route, then name
    uplinks.sort_by(|a, b| {
        a.oper_up
            .cmp(&b.oper_up)
            .then_with(|| b.is_default_route.cmp(&a.is_default_route))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut interfaces: Vec<LiveInterface> = raw
        .iter()
        .filter(|i| !is_noise_interface(&i.name))
        .map(|i| {
            let key = normalize_iface_key(&i.name);
            LiveInterface {
                name: i.name.clone(),
                description: i.description.clone(),
                admin_up: i.admin_up,
                oper_up: i.oper_up,
                ip: i.ip.clone(),
                speed_mbps: i.speed_mbps,
                rx_mbps: i.rx_mbps,
                tx_mbps: i.tx_mbps,
                errors: i.errors,
                is_uplink: uplink_keys.contains(&key),
            }
        })
        .collect();

    // Rank interfaces: admin-up & oper-down -> errors > 0 -> uplinks -> oper-up -> rest
    interfaces.sort_by_key(|i| {
        let prio = if i.admin_up && !i.oper_up {
            0u8
        } else if i.errors > 0 {
            1
        } else if i.is_uplink {
            2
        } else if i.oper_up {
            3
        } else {
            4
        };
        (prio, std::cmp::Reverse(i.errors), i.name.clone())
    });
    interfaces.truncate(MAX_DISPLAY_INTERFACES);

    (uplinks, interfaces)
}

fn build_alerts(
    uplinks: &[LiveUplink],
    interfaces: &[LiveInterface],
    internet: &LiveInternetCheck,
    bgp: Option<&LiveBgpSummary>,
    system: &LiveSystemInfo,
) -> Vec<LiveAlert> {
    let mut alerts = Vec::new();
    for u in uplinks {
        if !u.oper_up && u.admin_up {
            alerts.push(LiveAlert {
                severity: "danger".into(),
                title: format!("Link {} fora do ar", u.name),
                detail: u
                    .description
                    .clone()
                    .unwrap_or_else(|| "Interface de uplink com admin up e oper down.".into()),
            });
        }
    }
    if let Some(false) = internet.reachable {
        alerts.push(LiveAlert {
            severity: "danger".into(),
            title: "Sem saída para a internet (1.1.1.1)".into(),
            detail: format!(
                "Perda {}% a partir do equipamento.",
                internet.loss_pct.unwrap_or(100)
            ),
        });
    } else if internet.loss_pct.is_some_and(|l| l > 0)
        || internet.avg_rtt_ms.is_some_and(|r| r >= 120.0)
    {
        alerts.push(LiveAlert {
            severity: "warn".into(),
            title: "Internet com perda ou latência elevada".into(),
            detail: format!(
                "RTT {:.1} ms · Perda {}%",
                internet.avg_rtt_ms.unwrap_or(0.0),
                internet.loss_pct.unwrap_or(0)
            ),
        });
    }
    if let Some(bgp) = bgp {
        let down_peers: Vec<&LiveBgpPeer> = bgp.peers.iter().filter(|p| !p.established).collect();
        if !down_peers.is_empty() {
            let names: Vec<String> = down_peers
                .iter()
                .take(3)
                .map(|p| format!("{} ({})", p.ip, p.state))
                .collect();
            alerts.push(LiveAlert {
                severity: "danger".into(),
                title: format!("{} sessão(ões) BGP fora de Established", down_peers.len()),
                detail: names.join(", "),
            });
        }
    }
    for i in interfaces {
        if i.errors > 100 && i.oper_up {
            alerts.push(LiveAlert {
                severity: "warn".into(),
                title: format!("Erros na interface {}", i.name),
                detail: format!("{} erros acumulados de RX/TX.", i.errors),
            });
        }
    }
    if let Some(cpu) = system.cpu_pct {
        if cpu >= 85 {
            alerts.push(LiveAlert {
                severity: "warn".into(),
                title: format!("CPU elevada ({cpu}%)"),
                detail: "Uso de CPU acima de 85% via SNMP.".into(),
            });
        }
    }
    alerts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_router_ping_across_cisco_mikrotik_huawei_and_linux() {
        let cisco = "Sending 3, 100-byte ICMP Echos to 1.1.1.1, timeout is 1 seconds:\n!!!\nSuccess rate is 100 percent (3/3), round-trip min/avg/max = 4/5/6 ms";
        let c = parse_router_ping(Vendor::CiscoIosXe, cisco).unwrap();
        assert_eq!(c.reachable, Some(true));
        assert_eq!(c.loss_pct, Some(0));
        assert_eq!(c.avg_rtt_ms, Some(5.0));

        let mk = "  SEQ HOST       SIZE TTL TIME       STATUS\n    0 1.1.1.1      56  58 8ms120us\n    sent=3 received=3 packet-loss=0% min-rtt=8ms avg-rtt=9ms max-rtt=11ms";
        let m = parse_router_ping(Vendor::MikrotikRouterOs, mk).unwrap();
        assert_eq!(m.reachable, Some(true));
        assert_eq!(m.avg_rtt_ms, Some(9.0));

        let hw = "3 packet(s) transmitted\n3 packet(s) received\n0.00% packet loss\nround-trip min/avg/max = 10/11/12 ms";
        let h = parse_router_ping(Vendor::HuaweiVrp, &hw.replace('\n', ", ")).unwrap();
        assert_eq!(h.reachable, Some(true));
        assert_eq!(h.loss_pct, Some(0));
        assert_eq!(h.avg_rtt_ms, Some(11.0));

        let fail = "3 packets transmitted, 0 received, 100% packet loss, time 2005ms";
        let f = parse_router_ping(Vendor::Linux, fail).unwrap();
        assert_eq!(f.reachable, Some(false));
        assert_eq!(f.loss_pct, Some(100));
    }

    #[test]
    fn detects_dual_uplink_cisco_with_one_link_down_and_raises_alert() {
        let brief = "\
Interface              IP-Address      OK? Method Status                Protocol
GigabitEthernet0/0/0   187.10.0.2      YES NVRAM  up                    up
GigabitEthernet0/0/1   177.20.0.2      YES NVRAM  up                    down
GigabitEthernet0/0/2   10.10.0.1       YES NVRAM  up                    up";
        let desc = "\
Interface                      Status         Protocol Description
Gi0/0/0                        up             up       LINK VIVO DEDICADO
Gi0/0/1                        up             down     LINK CLARO BACKUP
Gi0/0/2                        up             up       LAN CLIENTES";
        let route = "*   187.10.0.1, from 187.10.0.1, via GigabitEthernet0/0/0";
        let raw_ifaces = parse_interfaces(Vendor::CiscoIosXe, brief, desc);
        let routes = parse_default_routes(Vendor::CiscoIosXe, route);
        let (uplinks, _) = classify_uplinks_and_interfaces(&raw_ifaces, &routes, None);
        assert_eq!(uplinks.len(), 2);
        assert_eq!(uplinks[0].name, "GigabitEthernet0/0/1");
        assert!(!uplinks[0].oper_up);
        assert_eq!(uplinks[1].name, "GigabitEthernet0/0/0");
        assert!(uplinks[1].oper_up);
        assert!(uplinks[1].is_default_route);

        let inet = LiveInternetCheck {
            reachable: Some(true),
            target: "1.1.1.1".into(),
            avg_rtt_ms: Some(6.0),
            loss_pct: Some(0),
            ..Default::default()
        };
        let alerts = build_alerts(&uplinks, &[], &inet, None, &LiveSystemInfo::default());
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].severity, "danger");
        assert!(alerts[0].title.contains("GigabitEthernet0/0/1"));
    }

    #[test]
    fn parses_cisco_iosxe_nexthop_lines_into_existing_default_route() {
        let route = "\
Routing entry for 0.0.0.0/0, supernet
  Known via \"static\", distance 1, metric 0, candidate default path
  Routing Descriptor Blocks:
  * 10.170.1.97
      nexthop 10.170.1.97 TenGigabitEthernet0/0/0.2025";
        let routes = parse_default_routes(Vendor::CiscoIosXe, route);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].gateway.as_deref(), Some("10.170.1.97"));
        assert_eq!(
            routes[0].interface.as_deref(),
            Some("TenGigabitEthernet0/0/0.2025")
        );
    }

    #[test]
    fn parses_bgp_summary_and_received_prefixes_and_skips_non_bgp() {
        let cisco_bgp = "\
BGP router identifier 187.10.0.2, local AS number 265990
Neighbor        V           AS MsgRcvd MsgSent   TblVer  InQ OutQ Up/Down  State/PfxRcd
200.1.1.1       4        26599  451230  110023  9100000    0    0 3d12h      925000
200.2.2.2       4        28100       0       0        1    0    0 never    Idle";
        let bgp = parse_bgp_summary(Vendor::CiscoIosXe, cisco_bgp).unwrap();
        assert_eq!(bgp.local_as, Some(265990));
        assert_eq!(bgp.total_peers, 2);
        assert_eq!(bgp.established_peers, 1);
        assert_eq!(bgp.total_prefixes_received, 925000);

        let mk_bgp = "0 E name=\"ptt-sp\" remote.address=187.16.216.253 remote.as=26162 uptime=4w1d prefix-count=245000";
        let mb = parse_bgp_summary(Vendor::MikrotikRouterOs, mk_bgp).unwrap();
        assert_eq!(mb.peers[0].prefixes_received, Some(245000));
        assert!(mb.peers[0].established);

        assert!(parse_bgp_summary(Vendor::CiscoIos, "% BGP not active").is_none());
    }

    #[test]
    fn extracts_existing_ro_community_and_ignores_rw_across_vendors() {
        let cisco_ro = "Community name: public_rw\nCommunity access: READ_WRITE\nCommunity name: noc_ro\nCommunity access: READ_ONLY\n";
        assert_eq!(
            extract_existing_ro_community(Vendor::CiscoIos, cisco_ro).as_deref(),
            Some("noc_ro")
        );

        let cisco_rw_only = "Community name: secret_rw\nCommunity access: READ_WRITE\n";
        assert_eq!(
            extract_existing_ro_community(Vendor::CiscoIos, cisco_rw_only),
            None
        );

        let mk_ro = " 0   name=\"rw_bad\" read-access=yes write-access=yes\n 1 * name=\"zerith*72\" read-access=yes write-access=no";
        assert_eq!(
            extract_existing_ro_community(Vendor::MikrotikRouterOs, mk_ro).as_deref(),
            Some("zerith*72")
        );

        let linux_ro = "# comment\nrwcommunity rw_comm\nrocommunity meu_snmp_ro 10.0.0.0/8\n";
        assert_eq!(
            extract_existing_ro_community(Vendor::Linux, linux_ro).as_deref(),
            Some("meu_snmp_ro")
        );
    }

    #[test]
    fn every_vendor_live_command_is_strictly_readonly() {
        let all_vendors = [
            Vendor::CiscoIos,
            Vendor::CiscoIosXe,
            Vendor::CiscoNxos,
            Vendor::CiscoXr,
            Vendor::HuaweiVrp,
            Vendor::HuaweiOlt,
            Vendor::ZteOlt,
            Vendor::FiberHomeOlt,
            Vendor::ParksOlt,
            Vendor::VsolOlt,
            Vendor::Datacom,
            Vendor::DatacomDmos,
            Vendor::DatacomDmswitch,
            Vendor::VyOS,
            Vendor::AristaEos,
            Vendor::Proxmox,
            Vendor::JuniperJunos,
            Vendor::MikrotikRouterOs,
            Vendor::FortinetFortiOs,
            Vendor::UbiquitiAirOs,
            Vendor::UbiquitiUnifi,
            Vendor::Linux,
            Vendor::Generic,
        ];
        for v in all_vendors {
            let spec = vendor_live_commands(v);
            let mut cmds = vec![spec.ping_cmd, spec.if_cmd, spec.route_cmd];
            cmds.extend(spec.if_desc_cmd);
            cmds.extend(spec.bgp_cmd);
            cmds.extend(spec.snmp_cmd);
            for cmd in cmds {
                assert_eq!(
                    classify_network_command(v, cmd),
                    NetCmdRisk::ReadOnly,
                    "vendor {v:?} command `{cmd}` MUST be ReadOnly"
                );
            }
        }
    }

    #[test]
    fn ephemeral_terminal_is_hidden_from_active_terminals() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::mpsc;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.write_all(b"\r\nR1#");
                let _ = stream.flush();
                let _ = done_rx.recv_timeout(Duration::from_secs(4));
            }
        });

        let cancel = Cancel::default();
        let host = Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: Instant::now() + Duration::from_secs(5),
            timeout: Duration::from_secs(5),
            host: &host,
        };
        let re = Regex::new(r"R1#\s*\z").ok();
        let target = format!("telnet://127.0.0.1:{port}");
        let tmp = tempfile::tempdir().unwrap();
        let (id, _, alive) = terminal::open_with_meta(
            OpenSpec {
                command: &target,
                cwd: tmp.path(),
                expect: re.as_ref(),
                timeout_dur: Duration::from_secs(3),
                auto_page: true,
                secrets: Vec::new(),
                vendor: Some("cisco_ios".into()),
                device: Some("R1".into()),
                host: Some("127.0.0.1".into()),
                role: Some("border".into()),
                client: None,
                vpn: None,
                transport: Some("telnet".into()),
                login_key: None,
                ephemeral: true,
            },
            &exec,
        )
        .unwrap();
        assert!(alive);
        let guard = EphemeralSessionGuard(Some(id.clone()));
        assert!(
            !terminal::list_active_terminals().iter().any(|t| t.id == id),
            "ephemeral live-summary session must stay hidden from active terminals"
        );
        drop(guard);
        let _ = done_tx.send(());
        let _ = handle.join();
    }
}
