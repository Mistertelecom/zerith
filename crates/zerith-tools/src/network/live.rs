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
    #[serde(default)]
    pub optics: Vec<LiveOptic>,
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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveOptic {
    pub interface: String,
    pub rx_dbm: Option<f64>,
    pub tx_dbm: Option<f64>,
    pub temp_c: Option<f64>,
    /// `"ok"` | `"warn"` | `"danger"` | `"unknown"`
    pub status: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiveNeighbor {
    pub local_interface: String,
    pub remote_name: String,
    pub remote_interface: Option<String>,
    pub ip: Option<String>,
    pub platform: Option<String>,
    pub inferred_vendor: Option<String>,
    /// `"CDP"` | `"LLDP"` | `"MNDP"` | `"ARP"`
    pub protocol: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceLogsResult {
    pub device_name: String,
    pub host: String,
    pub vendor: String,
    pub collected_ms: u64,
    pub lines: Vec<String>,
    pub raw_excerpt: String,
    /// `"ok"` | `"warn"` | `"danger"`
    pub severity: String,
    pub highlights: Vec<String>,
    pub ai_summary: Option<String>,
    pub ai_model: Option<String>,
    pub ai_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DevicePppoeResult {
    pub device_name: String,
    pub host: String,
    pub vendor: String,
    pub collected_ms: u64,
    pub active_sessions: Option<u64>,
    pub details: Vec<String>,
    pub raw_excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TracerouteHop {
    pub hop: u32,
    pub ip: Option<String>,
    pub rtt_ms: Option<f64>,
    pub raw: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceTracerouteResult {
    pub device_name: String,
    pub host: String,
    pub vendor: String,
    pub target: String,
    pub collected_ms: u64,
    pub hops: Vec<TracerouteHop>,
    pub raw_output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceBackupResult {
    pub device_name: String,
    pub host: String,
    pub saved_path: String,
    pub history_path: String,
    pub bytes: usize,
    pub line_count: usize,
    pub had_previous: bool,
    pub changed: bool,
    pub diff_text: String,
    pub collected_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceBackupDiffResult {
    pub device_name: String,
    pub host: String,
    pub previous_path: String,
    pub previous_modified_unix: Option<i64>,
    pub changed: bool,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub diff_text: String,
    pub collected_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceNeighborsResult {
    pub device_name: String,
    pub host: String,
    pub vendor: String,
    pub collected_ms: u64,
    pub neighbors: Vec<LiveNeighbor>,
    /// What the device calls itself, which is what its neighbors announce.
    #[serde(default)]
    pub hostname: Option<String>,
    pub raw_excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FleetDeviceSnapshot {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub vendor: String,
    pub role: String,
    pub reachable: bool,
    pub rtt_ms: Option<u64>,
    pub active_path: Option<String>,
    pub detected_os: Option<String>,
    pub uptime: Option<String>,
    pub cpu_pct: Option<u8>,
    pub mem_pct: Option<u8>,
    pub up_interfaces: usize,
    pub total_interfaces: usize,
    pub alerts: Vec<String>,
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
    optics: Vec<LiveOptic>,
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

    let optics = ssh_res.optics;
    let alerts = build_alerts(
        &uplinks,
        &interfaces,
        &optics,
        &internet,
        bgp.as_ref(),
        &system,
    );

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
        optics,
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
    ddm_cmd: Option<&'static str>,
    log_cmd: &'static str,
    pppoe_cmd: Option<&'static str>,
    neighbor_cmd: &'static str,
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
            ddm_cmd: Some("show interfaces transceiver"),
            log_cmd: "show logging",
            pppoe_cmd: Some("show pppoe summary"),
            neighbor_cmd: "show cdp neighbors detail",
        },
        Vendor::CiscoNxos => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1 count 3 timeout 1",
            if_cmd: "show interface brief",
            if_desc_cmd: Some("show interface description"),
            route_cmd: "show ip route 0.0.0.0/0",
            bgp_cmd: Some("show bgp ipv4 unicast summary"),
            snmp_cmd: Some("show snmp community"),
            ddm_cmd: Some("show interface transceiver details"),
            log_cmd: "show logging last 50",
            pppoe_cmd: None,
            neighbor_cmd: "show cdp neighbors detail",
        },
        Vendor::CiscoXr => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1 repeat 3 timeout 1",
            if_cmd: "show ipv4 interface brief",
            if_desc_cmd: Some("show interfaces description"),
            route_cmd: "show route 0.0.0.0/0",
            bgp_cmd: Some("show bgp summary"),
            snmp_cmd: Some("show running-config snmp-server community"),
            ddm_cmd: Some("show interfaces transceiver"),
            log_cmd: "show logging",
            pppoe_cmd: Some("show subscribers summary"),
            neighbor_cmd: "show cdp neighbors detail",
        },
        Vendor::MikrotikRouterOs => VendorCmdSpec {
            ping_cmd: "/ping 1.1.1.1 count=3 interval=300ms",
            if_cmd: "/interface print terse without-paging",
            if_desc_cmd: Some("/ip address print terse without-paging"),
            route_cmd: "/ip route print where dst-address=0.0.0.0/0 without-paging",
            bgp_cmd: Some("/routing bgp session print without-paging"),
            snmp_cmd: Some("/snmp community print without-paging"),
            ddm_cmd: None,
            log_cmd: "/log print without-paging",
            pppoe_cmd: Some("/ppp active print count-only"),
            neighbor_cmd: "/ip neighbor print detail without-paging",
        },
        Vendor::HuaweiVrp | Vendor::HuaweiOlt => VendorCmdSpec {
            ping_cmd: "ping -c 3 -t 1000 1.1.1.1",
            if_cmd: "display interface brief",
            if_desc_cmd: None,
            route_cmd: "display ip routing-table 0.0.0.0 0",
            bgp_cmd: (vendor == Vendor::HuaweiVrp).then_some("display bgp peer"),
            snmp_cmd: Some("display snmp-agent community read"),
            ddm_cmd: (vendor == Vendor::HuaweiVrp)
                .then_some("display transceiver diagnosis interface"),
            log_cmd: "display logbuffer",
            pppoe_cmd: (vendor == Vendor::HuaweiVrp).then_some("display access-user summary"),
            neighbor_cmd: "display lldp neighbor brief",
        },
        Vendor::JuniperJunos => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1 count 3 rapid",
            if_cmd: "show interfaces terse",
            if_desc_cmd: None,
            route_cmd: "show route 0.0.0.0/0",
            bgp_cmd: Some("show bgp summary"),
            snmp_cmd: Some("show configuration snmp"),
            ddm_cmd: Some("show interfaces diagnostics optics"),
            log_cmd: "show log messages",
            pppoe_cmd: Some("show subscribers summary"),
            neighbor_cmd: "show lldp neighbors",
        },
        Vendor::VyOS => VendorCmdSpec {
            ping_cmd: "ping -c 3 -W 1 1.1.1.1",
            if_cmd: "show interfaces",
            if_desc_cmd: None,
            route_cmd: "show ip route 0.0.0.0/0",
            bgp_cmd: Some("show ip bgp summary"),
            snmp_cmd: Some("show configuration commands | match snmp"),
            ddm_cmd: None,
            log_cmd: "show log",
            pppoe_cmd: Some("show pppoe-server sessions"),
            neighbor_cmd: "show lldp neighbors",
        },
        Vendor::AristaEos => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1 repeat 3 timeout 1",
            if_cmd: "show ip interface brief",
            if_desc_cmd: Some("show interfaces status"),
            route_cmd: "show ip route 0.0.0.0/0",
            bgp_cmd: Some("show ip bgp summary"),
            snmp_cmd: Some("show snmp community"),
            ddm_cmd: Some("show interfaces transceiver"),
            log_cmd: "show logging last 50",
            pppoe_cmd: None,
            neighbor_cmd: "show lldp neighbors detail",
        },
        Vendor::Datacom | Vendor::DatacomDmos | Vendor::DatacomDmswitch => VendorCmdSpec {
            ping_cmd: "ping 1.1.1.1",
            if_cmd: "show interface status",
            if_desc_cmd: None,
            route_cmd: "show ip route 0.0.0.0/0",
            bgp_cmd: Some("show bgp summary"),
            snmp_cmd: Some("show running-config snmp"),
            ddm_cmd: Some("show interfaces transceiver"),
            log_cmd: "show logging",
            pppoe_cmd: None,
            neighbor_cmd: "show lldp neighbors detail",
        },
        Vendor::FortinetFortiOs => VendorCmdSpec {
            ping_cmd: "execute ping 1.1.1.1",
            if_cmd: "get system interface physical",
            if_desc_cmd: None,
            route_cmd: "get router info routing-table static",
            bgp_cmd: Some("get router info bgp summary"),
            snmp_cmd: Some("show system snmp community"),
            ddm_cmd: None,
            log_cmd: "show log memory setting",
            pppoe_cmd: None,
            neighbor_cmd: "get system arp",
        },
        Vendor::Linux | Vendor::Proxmox => VendorCmdSpec {
            ping_cmd: "ping -c 3 -W 1 1.1.1.1",
            if_cmd: "ip -br addr",
            if_desc_cmd: None,
            route_cmd: "ip route",
            bgp_cmd: (vendor == Vendor::Linux).then_some("vtysh -c \"show bgp summary\""),
            snmp_cmd: Some("cat /etc/snmp/snmpd.conf"),
            ddm_cmd: None,
            log_cmd: "tail -n 60 /var/log/syslog",
            pppoe_cmd: Some("ip -br link"),
            neighbor_cmd: "ip neigh show",
        },
        Vendor::UbiquitiAirOs | Vendor::UbiquitiUnifi => VendorCmdSpec {
            ping_cmd: "ping -c 3 -W 1 1.1.1.1",
            if_cmd: "ip -br addr",
            if_desc_cmd: Some("mca-status"),
            route_cmd: "ip route",
            bgp_cmd: None,
            snmp_cmd: None,
            ddm_cmd: None,
            log_cmd: "tail -n 60 /var/log/messages",
            pppoe_cmd: None,
            neighbor_cmd: "ip neigh show",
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
            ddm_cmd: None,
            log_cmd: "show logging",
            pppoe_cmd: None,
            neighbor_cmd: "show lldp neighbors",
        },
    }
}

fn traceroute_cmd_for_vendor(vendor: Vendor, target: &str) -> String {
    match vendor {
        Vendor::MikrotikRouterOs => format!("/tool traceroute {target} count=2 use-dns=no"),
        Vendor::HuaweiVrp | Vendor::HuaweiOlt => format!("tracert -m 12 -w 1000 {target}"),
        Vendor::JuniperJunos => format!("traceroute {target} no-resolve"),
        Vendor::FortinetFortiOs => format!("execute traceroute {target}"),
        Vendor::Linux | Vendor::Proxmox | Vendor::VyOS => {
            format!("traceroute -n -m 12 -w 1 {target}")
        }
        Vendor::CiscoIos | Vendor::CiscoIosXe | Vendor::CiscoXr | Vendor::AristaEos => {
            format!("traceroute {target} numeric timeout 1")
        }
        _ => format!("traceroute {target}"),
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

/// Closes the local forward a telnet session went through.
struct ForwardGuard(String);

impl Drop for ForwardGuard {
    fn drop(&mut self) {
        let _ = super::ssh_native::close_local_tunnel(&self.0);
    }
}

struct EphemeralSshSession<'a> {
    id: String,
    vendor: Vendor,
    banner: String,
    exec: Exec<'a>,
    alive: bool,
    _guard: EphemeralSessionGuard,
    _forward: Option<ForwardGuard>,
}

impl<'a> EphemeralSshSession<'a> {
    fn run_ro(&mut self, cmd: &str, secs: u64) -> Option<String> {
        if !self.alive || self.exec.cancel.is_cancelled() || Instant::now() >= self.exec.deadline {
            return None;
        }
        if classify_network_command(self.vendor, cmd) != NetCmdRisk::ReadOnly {
            return None;
        }
        let prepared = super::prepare_network_command(self.vendor, cmd)
            .map(|(c, _)| c)
            .unwrap_or_else(|_| cmd.to_string());
        let Ok((out, still)) = terminal::send_session_command(
            "live_summary",
            &self.id,
            Some(&prepared),
            None,
            true,
            None,
            Duration::from_secs(secs),
            true,
            &self.exec,
        ) else {
            return None;
        };
        if !still {
            self.alive = false;
        }
        if out.contains(terminal::UNSYNCED_NOTE) {
            let _ = terminal::interrupt_terminal(&self.id);
        }
        Some(out)
    }

    /// Runs a capture command such as `show running-config` (may be flagged as config-read or non-ReadOnly backup verb).
    fn run_backup_capture(&mut self, cmd: &str, secs: u64) -> Result<String, String> {
        if !self.alive || self.exec.cancel.is_cancelled() {
            return Err("sessão indisponível ou cancelada".into());
        }
        let prepared = super::prepare_network_command(self.vendor, cmd)
            .map(|(c, _)| c)
            .unwrap_or_else(|_| cmd.to_string());
        let (out, still) = terminal::send_session_command_with(
            "live_backup",
            &self.id,
            Some(&prepared),
            None,
            true,
            None,
            Duration::from_secs(secs),
            true,
            true,
            &self.exec,
        )
        .map_err(|e| e.to_string())?;
        if !still {
            self.alive = false;
        }
        Ok(out)
    }
}

fn open_ephemeral_ro_ssh<'a>(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &'a Cancel,
    host_binding: &'a Host,
    direct_budget: Duration,
) -> Result<EphemeralSshSession<'a>, String> {
    if dev.transport == DeviceTransport::Serial || dev.host.trim().is_empty() {
        return Err("Dispositivo serial ou sem host cadastrado.".into());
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
            return Err(format!(
                "{}:{} não respondeu TCP em 1.8s.",
                work_dev.host.trim(),
                eff_port
            ));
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
    let total_budget = if has_jump {
        direct_budget.max(Duration::from_secs(24))
    } else {
        direct_budget
    };
    let exec = Exec {
        cancel,
        deadline: Instant::now() + total_budget,
        timeout: total_budget,
        host: host_binding,
    };

    let re = Regex::new(LOGIN_EXPECT).ok();
    // Closed with the session: these reads are short and many.
    let forward = if work_dev.transport == DeviceTransport::Telnet && has_jump {
        let jump_pw = super::resolve_jump_password(&work_dev, &root, &client_profiles, cwd);
        super::telnet_forward(&work_dev, jump_pw.as_deref(), open_timeout)
            .map_err(|e| e.to_string())?
    } else {
        None
    };
    let open_cmd = match &forward {
        Some(f) => format!("telnet://{}", f.local_addr),
        None => build_connect_command(&work_dev).map_err(|e| format!("SSH live: {e}"))?,
    };
    let forward = forward.map(|f| ForwardGuard(f.id));

    let open_ephemeral = |cmd: &str,
                          d: &DeviceEntry,
                          sec: Vec<String>|
     -> std::result::Result<(String, String, bool), String> {
        let spec = OpenSpec {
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
        };
        if d.transport == DeviceTransport::Ssh && !d.legacy_ssh {
            let eff_port = if d.port == 0 { 22 } else { d.port };
            let id_file = d
                .identity_file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from);
            let jump_pw = super::resolve_jump_password(d, &root, &client_profiles, cwd);
            let target_hop = super::ssh_native::SshHop {
                host: d.host.trim().to_string(),
                port: eff_port,
                user: login_user(d, d.user.trim()),
                password: password.clone(),
                identity_file: id_file,
            };
            match super::ssh_native::open_interactive_shell(
                d.jump_host.as_deref(),
                jump_pw,
                d.user.trim(),
                target_hop,
                open_timeout,
            ) {
                Ok(native) => {
                    return terminal::open_native_ssh(spec, native, &exec)
                        .map_err(|e| e.to_string())
                }
                Err(super::ssh_native::SshOpenError::FallbackToOsSsh(_)) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        terminal::open_with_meta(spec, &exec).map_err(|e| e.to_string())
    };

    let (mut id, mut banner, mut alive) = open_ephemeral(&open_cmd, &work_dev, secrets.clone())?;
    let mut guard = EphemeralSessionGuard(Some(id.clone()));

    if !alive
        && work_dev.transport == DeviceTransport::Ssh
        && !work_dev.legacy_ssh
        && ssh_needs_legacy(&banner)
    {
        drop(guard);
        work_dev.legacy_ssh = true;
        if let Ok(legacy_cmd) = build_connect_command(&work_dev) {
            if let Ok((new_id, new_banner, new_alive)) =
                open_ephemeral(&legacy_cmd, &work_dev, secrets.clone())
            {
                id = new_id;
                banner = new_banner;
                alive = new_alive;
                guard = EphemeralSessionGuard(Some(id.clone()));
            } else {
                guard = EphemeralSessionGuard(None);
            }
        } else {
            guard = EphemeralSessionGuard(None);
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
        return Err(format!(
            "Sessão SSH/Telnet não autenticou para o resumo ao vivo (verifique cofre/chave/salto).{suffix}"
        ));
    }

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
        return Err("Sessão encerrou após login.".into());
    }

    Ok(EphemeralSshSession {
        id,
        vendor: work_dev.vendor,
        banner,
        exec,
        alive,
        _guard: guard,
        _forward: forward,
    })
}

fn with_failover_ro_ssh<T, F>(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &Cancel,
    direct_budget: Duration,
    mut op: F,
) -> Result<T, String>
where
    F: FnMut(&mut EphemeralSshSession<'_>, &DeviceEntry) -> Result<T, String>,
{
    let host_binding = Host::default();
    let candidates = dev.access_candidates();
    let mut last_err = String::from("Nenhum caminho de acesso disponível.");
    for (_label, cand) in candidates {
        if cancel.is_cancelled() {
            return Err("Operação cancelada.".into());
        }
        match open_ephemeral_ro_ssh(
            &cand,
            client_profile,
            cwd,
            cancel,
            &host_binding,
            direct_budget,
        ) {
            Ok(mut sess) => return op(&mut sess, &cand),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn collect_via_ssh(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &Cancel,
) -> SshCollectResult {
    let mut res = SshCollectResult::default();
    let host_binding = Host::default();
    let mut sess = match open_ephemeral_ro_ssh(
        dev,
        client_profile,
        cwd,
        cancel,
        &host_binding,
        Duration::from_secs(16),
    ) {
        Ok(s) => s,
        Err(msg) => {
            res.warnings.push(msg);
            return res;
        }
    };

    res.ran = true;
    res.hostname = extract_hostname_from_output(&sess.banner, sess.vendor);
    res.os = extract_os_from_output(&sess.banner, None);
    let spec = vendor_live_commands(sess.vendor);

    // 1. Interfaces & descriptions/IPs (fast essential state first)
    let if_out = sess.run_ro(spec.if_cmd, 4).unwrap_or_default();
    let desc_out = spec
        .if_desc_cmd
        .and_then(|c| sess.run_ro(c, 4))
        .unwrap_or_default();
    if !if_out.is_empty() || !desc_out.is_empty() {
        res.interfaces = parse_interfaces(sess.vendor, &if_out, &desc_out);
    }

    // 2. Default routes (0.0.0.0/0 uplinks)
    if let Some(route_out) = sess.run_ro(spec.route_cmd, 3) {
        res.default_routes = parse_default_routes(sess.vendor, &route_out);
    }

    // 3. BGP summary + received prefixes (if supported)
    if let Some(bgp_cmd) = spec.bgp_cmd {
        if let Some(bgp_out) = sess.run_ro(bgp_cmd, 4) {
            res.bgp = parse_bgp_summary(sess.vendor, &bgp_out);
        }
    }

    // 4. Inspect existing read-only SNMP communities without mutating anything
    if let Some(snmp_cmd) = spec.snmp_cmd {
        if let Some(snmp_out) = sess.run_ro(snmp_cmd, 3) {
            if let Some(comm) = extract_existing_ro_community(sess.vendor, &snmp_out) {
                res.discovered_ro_community = Some(comm);
            } else if !has_cli_error_text(&snmp_out) {
                res.snmp_checked_empty = true;
            }
        }
    }

    // 4b. Optical DDM (SFP Rx/Tx dBm) via CLI when vendor supports it
    if let Some(ddm_cmd) = spec.ddm_cmd {
        if let Some(ddm_out) = sess.run_ro(ddm_cmd, 3) {
            res.optics = parse_optics(sess.vendor, &ddm_out);
        }
    } else if sess.vendor == Vendor::MikrotikRouterOs {
        let sfps: Vec<String> = res
            .interfaces
            .iter()
            .filter(|i| {
                i.oper_up
                    && i.name.to_ascii_lowercase().contains("sfp")
                    && i.name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
            .take(4)
            .map(|i| i.name.clone())
            .collect();
        for sfp in sfps {
            let cmd = format!("/interface ethernet monitor {sfp} once");
            if let Some(out) = sess.run_ro(&cmd, 2) {
                let mut parsed = parse_optics(sess.vendor, &format!("interface: {sfp}\n{out}"));
                res.optics.append(&mut parsed);
            }
        }
    }

    // 5. Internet latency from the router itself (`1.1.1.1`) last so slow pings
    //    cannot exhaust the budget before interfaces/uplinks/BGP are collected.
    if let Some(ping_out) = sess.run_ro(spec.ping_cmd, 4) {
        if let Some(inet) = parse_router_ping(sess.vendor, &ping_out) {
            res.internet = Some(inet);
        }
    }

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
            // `/ip address print terse without-paging`: " 0   address=1.2.10.2/30 ... interface=ether1-WAN1"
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
            // Primary: "GigabitEthernet0/0/0  1.2.10.2  YES NVRAM  up                    up"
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

/// Like [`extract_kv_value`], for an unquoted value with spaces in it
/// (`interface=VLAN OSPF /30 address=...`): up to the next `key=`.
fn extract_kv_spaced(line: &str, key: &str) -> Option<String> {
    let rest = &line[line.find(key)? + key.len()..];
    if rest.starts_with('"') {
        return extract_kv_value(line, key);
    }
    let is_key = |w: &str| {
        w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
    };
    let words: Vec<&str> = rest.split_whitespace().take_while(|w| !is_key(w)).collect();
    (!words.is_empty()).then(|| words.join(" "))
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
        // Cisco: "*   1.2.10.1, from 1.2.10.1, via GigabitEthernet0/0/0"
        // or Huawei: "0.0.0.0/0   Static  60   0   RD   1.2.10.1   GigabitEthernet0/0/1"
        // or Linux: "default via 192.168.1.1 dev eth0 proto static"
        // or MikroTik: "0 A S dst-address=0.0.0.0/0 gateway=1.2.10.1 ... interface=ether1"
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
                // Bare "* 1.2.10.1" or Huawei column IP not equal to 0.0.0.0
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
            // "0 E name=\"peer-vivo\" remote.address=1.2.11.1 remote.as=26599 ... prefix-count=910000"
            // or v6: "0 E name=\"ptt\" instance=default remote-address=1.2.16.253 remote-as=26162 ... state=established prefix-count=240000"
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
            // "1.2.11.1   4   26599  12345  12000  999  0  0  3d12h   925000"
            // or Down:
            // "1.2.22.2   4   28100  0      0      0    0  0  never   Idle" (or Active / (Admin))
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
    optics: &[LiveOptic],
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
    for o in optics
        .iter()
        .filter(|o| o.status == "danger" || o.status == "warn")
        .take(3)
    {
        alerts.push(LiveAlert {
            severity: o.status.clone(),
            title: format!("Óptica degradada em {}", o.interface),
            detail: o.note.clone().unwrap_or_else(|| {
                format!(
                    "Rx {} dBm · Tx {} dBm",
                    o.rx_dbm
                        .map(|v| format!("{v:.1}"))
                        .unwrap_or_else(|| "—".into()),
                    o.tx_dbm
                        .map(|v| format!("{v:.1}"))
                        .unwrap_or_else(|| "—".into())
                )
            }),
        });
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

// --- Optics (DDM / SFP), Logs, PPPoE, Traceroute, Neighbors, Backup/Diff, Fleet ---

fn optic_status_and_note(
    rx: Option<f64>,
    tx: Option<f64>,
    temp: Option<f64>,
) -> (String, Option<String>) {
    if let Some(rx_v) = rx {
        if rx_v <= -27.0 || rx_v > 0.0 {
            return (
                "danger".into(),
                Some(format!(
                    "RX crítico ({rx_v:.1} dBm) — risco de queda/perda."
                )),
            );
        }
    }
    if let Some(t) = temp {
        if t >= 75.0 {
            return (
                "danger".into(),
                Some(format!("Temperatura SFP crítica ({t:.1} °C).")),
            );
        }
    }
    if let Some(rx_v) = rx {
        if rx_v <= -24.0 {
            return (
                "warn".into(),
                Some(format!(
                    "RX atenuado ({rx_v:.1} dBm) — revisar fibra/patch."
                )),
            );
        }
    }
    if let Some(t) = temp {
        if t >= 65.0 {
            return (
                "warn".into(),
                Some(format!("Temperatura SFP elevada ({t:.1} °C).")),
            );
        }
    }
    if rx.is_some() || tx.is_some() {
        ("ok".into(), None)
    } else {
        ("unknown".into(), None)
    }
}

pub(crate) fn parse_optics(vendor: Vendor, output: &str) -> Vec<LiveOptic> {
    if output.trim().is_empty() || has_cli_error_text(output) {
        return Vec::new();
    }
    let mut out: Vec<LiveOptic> = Vec::new();
    let re_cisco_tab = Regex::new(
        r"^([A-Za-z]{1,4}\d+(?:/\d+)*(?:\.\d+)?)\s+(-?\d+(?:\.\d+)?)\s+\d+(?:\.\d+)?\s+\d+(?:\.\d+)?\s+(-?\d+(?:\.\d+)?)\s+(-?\d+(?:\.\d+)?)",
    )
    .ok();
    let re_dbm = Regex::new(r"(-?\d+(?:\.\d+)?)\s*(?:dBm|dbm)?").ok();
    let re_iface_hdr = Regex::new(
        r"(?i)(?:Interface(?:\s+Name)?|Port|interface)\s*[:=]\s*([A-Za-z0-9_./:-]+)|^(?:Physical interface|Ethernet\S+|TenGig\S+|Gigabit\S+|XGigabit\S+|sfp\S+)\s*[:\s]*([A-Za-z0-9_./:-]*)",
    )
    .ok();

    let mut cur_iface: Option<String> = None;
    let mut cur_rx: Option<f64> = None;
    let mut cur_tx: Option<f64> = None;
    let mut cur_temp: Option<f64> = None;

    let flush_current = |out: &mut Vec<LiveOptic>,
                         iface: &mut Option<String>,
                         rx: &mut Option<f64>,
                         tx: &mut Option<f64>,
                         temp: &mut Option<f64>| {
        if let Some(name) = iface.take() {
            if rx.is_some() || tx.is_some() {
                let (status, note) = optic_status_and_note(*rx, *tx, *temp);
                if !out.iter().any(|o| o.interface == name) {
                    out.push(LiveOptic {
                        interface: name,
                        rx_dbm: *rx,
                        tx_dbm: *tx,
                        temp_c: *temp,
                        status,
                        note,
                    });
                }
            }
        }
        *rx = None;
        *tx = None;
        *temp = None;
    };

    for line in output.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if matches!(
            vendor,
            Vendor::CiscoIos | Vendor::CiscoIosXe | Vendor::CiscoXr | Vendor::AristaEos
        ) {
            if let Some(caps) = re_cisco_tab.as_ref().and_then(|r| r.captures(l)) {
                let iface = caps[1].to_string();
                let temp = caps[2].parse::<f64>().ok();
                let tx = caps[3].parse::<f64>().ok();
                let rx = caps[4].parse::<f64>().ok();
                let (status, note) = optic_status_and_note(rx, tx, temp);
                out.push(LiveOptic {
                    interface: iface,
                    rx_dbm: rx,
                    tx_dbm: tx,
                    temp_c: temp,
                    status,
                    note,
                });
                continue;
            }
        }
        // Huawei brief table: "XGigabitEthernet0/0/1  35.2  3.31  18.5  -2.10  -3.45"
        if matches!(vendor, Vendor::HuaweiVrp | Vendor::HuaweiOlt)
            && (l.starts_with("XGig")
                || l.starts_with("10GE")
                || l.starts_with("GE")
                || l.starts_with("Gig"))
        {
            let cols: Vec<&str> = l.split_whitespace().collect();
            if cols.len() >= 6 {
                if let (Ok(temp), Ok(tx), Ok(rx)) = (
                    cols[1].parse::<f64>(),
                    cols[cols.len() - 2].parse::<f64>(),
                    cols[cols.len() - 1].parse::<f64>(),
                ) {
                    let iface = cols[0].to_string();
                    let (status, note) = optic_status_and_note(Some(rx), Some(tx), Some(temp));
                    out.push(LiveOptic {
                        interface: iface,
                        rx_dbm: Some(rx),
                        tx_dbm: Some(tx),
                        temp_c: Some(temp),
                        status,
                        note,
                    });
                    continue;
                }
            }
        }

        let low = l.to_ascii_lowercase();
        let is_metric_kv = low.starts_with("sfp-")
            || low.contains("rx-power")
            || low.contains("tx-power")
            || low.contains("rx power")
            || low.contains("tx power")
            || low.contains("laser ")
            || low.contains("optical ")
            || low.contains("temperature")
            || low.starts_with("temp");
        if !is_metric_kv {
            if let Some(caps) = re_iface_hdr.as_ref().and_then(|r| r.captures(l)) {
                let found = caps
                    .get(1)
                    .map(|m| m.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| l.split_whitespace().next().map(|s| s.trim_end_matches(':')));
                if let Some(name) = found {
                    let n_low = name.to_ascii_lowercase();
                    if !matches!(
                        n_low.as_str(),
                        "interface" | "port" | "physical" | "status" | "temperature"
                    ) {
                        flush_current(
                            &mut out,
                            &mut cur_iface,
                            &mut cur_rx,
                            &mut cur_tx,
                            &mut cur_temp,
                        );
                        cur_iface = Some(name.to_string());
                        continue;
                    }
                }
            }
        }
        if cur_iface.is_some() {
            if let Some(rhs) = l.split([':', '=']).nth(1) {
                if let Some(val) = re_dbm
                    .as_ref()
                    .and_then(|r| r.captures(rhs.trim()))
                    .and_then(|c| c[1].parse::<f64>().ok())
                {
                    if low.contains("rx-power")
                        || low.contains("rx power")
                        || low.contains("laser rx")
                        || low.contains("optical receive")
                    {
                        cur_rx = Some(val);
                    } else if low.contains("tx-power")
                        || low.contains("tx power")
                        || low.contains("laser tx")
                        || low.contains("optical transmit")
                    {
                        cur_tx = Some(val);
                    } else if low.contains("temperature") || low.contains("temp") {
                        cur_temp = Some(val);
                    }
                }
            }
        }
    }
    flush_current(
        &mut out,
        &mut cur_iface,
        &mut cur_rx,
        &mut cur_tx,
        &mut cur_temp,
    );

    // Sort danger -> warn -> ok -> unknown, then interface name
    out.sort_by_key(|o| {
        let prio = match o.status.as_str() {
            "danger" => 0u8,
            "warn" => 1,
            "ok" => 2,
            _ => 3,
        };
        (prio, o.interface.clone())
    });
    out
}

/// Fast local heuristic log analyzer (runs always and backs AI log analysis if AI is unavailable).
pub fn heuristic_analyze_logs(lines: &[String]) -> (String, Vec<String>) {
    let mut highlights: Vec<String> = Vec::new();
    let mut severity = "ok";

    let mut bgp_events = 0usize;
    let mut link_flaps = 0usize;
    let mut auth_fails = 0usize;
    let mut errors_or_drops = 0usize;
    let mut hw_or_mem = 0usize;

    for line in lines {
        let low = line.to_ascii_lowercase();
        if low.contains("%bgp")
            || (low.contains("bgp")
                && (low.contains("down") || low.contains("reset") || low.contains("notification")))
        {
            bgp_events += 1;
        }
        if low.contains("lineproto")
            || low.contains("linkdown")
            || low.contains("changed state to down")
            || low.contains("link down")
            || low.contains("pppoe") && low.contains("terminat")
        {
            link_flaps += 1;
        }
        if low.contains("failed password")
            || low.contains("authentication fail")
            || low.contains("login failure")
            || low.contains("auth fail")
            || low.contains("brute")
        {
            auth_fails += 1;
        }
        if low.contains("crc")
            || low.contains("input error")
            || low.contains("packet drop")
            || low.contains("duplex mismatch")
            || low.contains("err-disabled")
        {
            errors_or_drops += 1;
        }
        if low.contains("out of memory")
            || low.contains("oom")
            || low.contains("temperature")
            || low.contains("fan fail")
            || low.contains("high cpu")
            || low.contains("%sys-2-")
            || low.contains("traceback")
        {
            hw_or_mem += 1;
        }
    }

    if bgp_events > 0 {
        severity = "danger";
        highlights.push(format!("{bgp_events} evento(s) de BGP/queda nos logs"));
    }
    if hw_or_mem > 0 {
        severity = "danger";
        highlights.push(format!(
            "{hw_or_mem} alerta(s) crítico(s) de hardware/CPU/memória"
        ));
    }
    if link_flaps > 0 {
        if severity == "ok" {
            severity = "warn";
        }
        highlights.push(format!(
            "{link_flaps} oscilação(ões) ou queda(s) de interface"
        ));
    }
    if errors_or_drops > 0 {
        if severity == "ok" {
            severity = "warn";
        }
        highlights.push(format!(
            "{errors_or_drops} ocorrência(s) de CRC/erro/err-disable"
        ));
    }
    if auth_fails >= 3 {
        if severity == "ok" {
            severity = "warn";
        }
        highlights.push(format!("{auth_fails} falha(s) de autenticação SSH/login"));
    }
    if highlights.is_empty() {
        highlights.push(if lines.is_empty() {
            "Nenhum log recente retornado pelo equipamento.".into()
        } else {
            format!(
                "{} linhas analisadas sem anomalias críticas aparentes.",
                lines.len()
            )
        });
    }

    (severity.into(), highlights)
}

pub fn collect_device_logs(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &Cancel,
) -> Result<DeviceLogsResult, String> {
    let started = Instant::now();
    with_failover_ro_ssh(
        dev,
        client_profile,
        cwd,
        cancel,
        Duration::from_secs(16),
        |sess, cand| {
            let spec = vendor_live_commands(sess.vendor);
            let raw = sess.run_ro(spec.log_cmd, 8).ok_or_else(|| {
                "Equipamento não retornou logs dentro do tempo limite.".to_string()
            })?;
            let mut scrubbed = raw;
            for sec in zerith_core::secrets::known_secrets() {
                if !sec.is_empty() {
                    scrubbed = scrubbed.replace(&sec, "[redacted]");
                }
            }
            let all_lines: Vec<String> = scrubbed
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.trim().is_empty())
                .map(str::to_string)
                .collect();
            let start = all_lines.len().saturating_sub(60);
            let lines = all_lines[start..].to_vec();
            let raw_excerpt = lines.join("\n");
            let (severity, highlights) = heuristic_analyze_logs(&lines);
            Ok(DeviceLogsResult {
                device_name: dev.name.clone(),
                host: cand.host.clone(),
                vendor: cand.vendor.as_str().to_string(),
                collected_ms: started.elapsed().as_millis() as u64,
                lines,
                raw_excerpt,
                severity,
                highlights,
                ai_summary: None,
                ai_model: None,
                ai_error: None,
            })
        },
    )
}

pub(crate) fn parse_pppoe_summary(_vendor: Vendor, output: &str) -> (Option<u64>, Vec<String>) {
    let mut count: Option<u64> = None;
    let mut details = Vec::new();
    let re_total_sessions = Regex::new(
        r"(?i)(?:total(?:\s+active)?(?:\s+pppoe)?\s+sessions?|total\s+users?|active\s+sessions?|subscribers\s+total)\s*[:= ]\s*(\d+)|^(\d+)\s+session|^(\d+)$",
    )
    .ok();

    let mut ppp_links = 0u64;
    for line in output.lines() {
        let l = line.trim();
        if l.is_empty() || has_cli_error_text(l) {
            continue;
        }
        if l.to_ascii_lowercase().starts_with("ppp") || l.contains("ppp-") {
            ppp_links += 1;
        }
        if details.len() < 12 {
            details.push(l.to_string());
        }
        if count.is_none() {
            if let Some(caps) = re_total_sessions.as_ref().and_then(|r| r.captures(l)) {
                for idx in 1..=3 {
                    if let Some(m) = caps.get(idx).and_then(|m| m.as_str().parse::<u64>().ok()) {
                        count = Some(m);
                        break;
                    }
                }
            } else if l.chars().all(|c| c.is_ascii_digit()) {
                count = l.parse::<u64>().ok();
            }
        }
    }
    if count.is_none() && ppp_links > 0 {
        count = Some(ppp_links);
    }
    (count, details)
}

pub fn collect_device_pppoe(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &Cancel,
) -> Result<DevicePppoeResult, String> {
    let started = Instant::now();
    with_failover_ro_ssh(
        dev,
        client_profile,
        cwd,
        cancel,
        Duration::from_secs(14),
        |sess, cand| {
            let spec = vendor_live_commands(sess.vendor);
            let cmd = spec.pppoe_cmd.ok_or_else(|| {
                format!(
                    "Coleta rápida de sessões PPPoE não mapeada para {}.",
                    sess.vendor.as_str()
                )
            })?;
            let raw = sess
                .run_ro(cmd, 6)
                .ok_or_else(|| "Equipamento não respondeu ao comando de PPPoE.".to_string())?;
            let (active_sessions, details) = parse_pppoe_summary(sess.vendor, &raw);
            let raw_excerpt = details.join("\n");
            Ok(DevicePppoeResult {
                device_name: dev.name.clone(),
                host: cand.host.clone(),
                vendor: cand.vendor.as_str().to_string(),
                collected_ms: started.elapsed().as_millis() as u64,
                active_sessions,
                details,
                raw_excerpt,
            })
        },
    )
}

pub fn validate_traceroute_target(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 128 {
        return Err("Informe um IP ou hostname válido para traceroute.".into());
    }
    if t.starts_with('-') {
        return Err("Alvo de traceroute não pode começar com `-`.".into());
    }
    if !t
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '_'))
    {
        return Err("Alvo de traceroute contém caracteres inválidos.".into());
    }
    Ok(t.to_string())
}

pub(crate) fn parse_traceroute(output: &str) -> Vec<TracerouteHop> {
    let mut hops = Vec::new();
    let re_hop = Regex::new(r"^\s*(\d{1,2})\s+(.+)$").ok();
    let re_ip = Regex::new(r"(\d{1,3}(?:\.\d{1,3}){3})").ok();
    let re_rtt = Regex::new(r"(\d+(?:\.\d+)?)\s*(?:ms|msec)\b").ok();

    for line in output.lines() {
        let l = line.trim();
        let Some(caps) = re_hop.as_ref().and_then(|r| r.captures(l)) else {
            continue;
        };
        let Ok(hop) = caps[1].parse::<u32>() else {
            continue;
        };
        if hop == 0 || hop > 64 {
            continue;
        }
        let body = caps[2].trim();
        let ip = re_ip
            .as_ref()
            .and_then(|r| r.captures(body))
            .map(|c| c[1].to_string());
        let rtt_ms = re_rtt
            .as_ref()
            .and_then(|r| r.captures(body))
            .and_then(|c| c[1].parse::<f64>().ok());
        hops.push(TracerouteHop {
            hop,
            ip,
            rtt_ms,
            raw: l.to_string(),
        });
    }
    hops
}

pub fn collect_device_traceroute(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    target: &str,
    cwd: &Path,
    cancel: &Cancel,
) -> Result<DeviceTracerouteResult, String> {
    let target = validate_traceroute_target(target)?;
    let started = Instant::now();
    with_failover_ro_ssh(
        dev,
        client_profile,
        cwd,
        cancel,
        Duration::from_secs(20),
        |sess, cand| {
            let cmd = traceroute_cmd_for_vendor(sess.vendor, &target);
            let raw = sess
                .run_ro(&cmd, 12)
                .ok_or_else(|| "Traceroute não completou a tempo.".to_string())?;
            let hops = parse_traceroute(&raw);
            let raw_output = raw.lines().take(40).collect::<Vec<_>>().join("\n");
            Ok(DeviceTracerouteResult {
                device_name: dev.name.clone(),
                host: cand.host.clone(),
                vendor: cand.vendor.as_str().to_string(),
                target: target.clone(),
                collected_ms: started.elapsed().as_millis() as u64,
                hops,
                raw_output,
            })
        },
    )
}

pub(crate) fn parse_neighbors(vendor: Vendor, output: &str) -> Vec<LiveNeighbor> {
    if output.trim().is_empty() || has_cli_error_text(output) {
        return Vec::new();
    }
    let mut neighbors = Vec::new();
    let re_ip = Regex::new(r"(\d{1,3}(?:\.\d{1,3}){3})").ok();

    if matches!(
        vendor,
        Vendor::CiscoIos
            | Vendor::CiscoIosXe
            | Vendor::CiscoNxos
            | Vendor::CiscoXr
            | Vendor::AristaEos
            | Vendor::Datacom
            | Vendor::DatacomDmos
            | Vendor::DatacomDmswitch
    ) {
        // Parse CDP/LLDP detail stanzas separated by `-------------------------` or blank blocks
        let mut device_id: Option<String> = None;
        let mut ip: Option<String> = None;
        let mut platform: Option<String> = None;
        let mut local_if: Option<String> = None;
        let mut remote_if: Option<String> = None;
        let proto = if output.to_ascii_lowercase().contains("chassis id") {
            "LLDP"
        } else {
            "CDP"
        };

        let flush = |out: &mut Vec<LiveNeighbor>,
                     did: &mut Option<String>,
                     ip: &mut Option<String>,
                     plat: &mut Option<String>,
                     lif: &mut Option<String>,
                     rif: &mut Option<String>| {
            if let Some(name) = did.take() {
                let inf = super::infer_vendor_from_metadata(&name, "", plat.as_deref(), &[])
                    .map(|v| v.as_str().to_string());
                out.push(LiveNeighbor {
                    local_interface: lif.take().unwrap_or_else(|| "—".into()),
                    remote_name: name,
                    remote_interface: rif.take(),
                    ip: ip.take(),
                    platform: plat.take(),
                    inferred_vendor: inf,
                    protocol: proto.into(),
                });
            } else {
                *ip = None;
                *plat = None;
                *lif = None;
                *rif = None;
            }
        };

        for line in output.lines() {
            let l = line.trim();
            if l.starts_with("----") {
                flush(
                    &mut neighbors,
                    &mut device_id,
                    &mut ip,
                    &mut platform,
                    &mut local_if,
                    &mut remote_if,
                );
                continue;
            }
            if let Some(rest) = l.strip_prefix("Device ID:") {
                flush(
                    &mut neighbors,
                    &mut device_id,
                    &mut ip,
                    &mut platform,
                    &mut local_if,
                    &mut remote_if,
                );
                device_id = Some(rest.trim().to_string());
            } else if let Some(rest) = l.strip_prefix("System Name:") {
                if device_id.is_none() {
                    device_id = Some(rest.trim().to_string());
                }
            } else if (l.starts_with("IP address:")
                || l.starts_with("IPv4 Address:")
                || l.starts_with("Management Address"))
                && ip.is_none()
            {
                if let Some(found) = re_ip.as_ref().and_then(|r| r.captures(l)) {
                    ip = Some(found[1].to_string());
                }
            } else if let Some(rest) = l.strip_prefix("Platform:") {
                let p = rest.split(',').next().unwrap_or(rest).trim();
                if !p.is_empty() {
                    platform = Some(p.to_string());
                }
            } else if let Some(rest) = l.strip_prefix("System Description:") {
                if platform.is_none() && !rest.trim().is_empty() {
                    platform = Some(rest.trim().chars().take(60).collect());
                }
            } else if l.starts_with("Interface:") {
                let parts: Vec<&str> = l.split(',').collect();
                if let Some(left) = parts.first().and_then(|s| s.strip_prefix("Interface:")) {
                    local_if = Some(left.trim().to_string());
                }
                if let Some(right) = parts.get(1) {
                    if let Some(rp) = right.split(':').nth(1) {
                        remote_if = Some(rp.trim().to_string());
                    }
                }
            } else if let Some(rest) = l.strip_prefix("Local Interface:") {
                local_if = Some(rest.trim().to_string());
            } else if let Some(rest) = l.strip_prefix("Port id:") {
                remote_if = Some(rest.trim().to_string());
            }
        }
        flush(
            &mut neighbors,
            &mut device_id,
            &mut ip,
            &mut platform,
            &mut local_if,
            &mut remote_if,
        );
        if !neighbors.is_empty() {
            return neighbors;
        }
    }

    if vendor == Vendor::MikrotikRouterOs {
        let chunks = output.split("\n\n");
        for chunk in chunks {
            let flat = chunk.split_whitespace().collect::<Vec<_>>().join(" ");
            if !flat.contains("interface=") {
                continue;
            }
            let lif = extract_kv_spaced(&flat, "interface=").unwrap_or_else(|| "—".into());
            let ip = extract_kv_value(&flat, "address=")
                .or_else(|| extract_kv_value(&flat, "address4="));
            let identity = extract_kv_value(&flat, "identity=");
            let mac = extract_kv_value(&flat, "mac-address=");
            let platform = extract_kv_value(&flat, "platform=")
                .or_else(|| extract_kv_value(&flat, "version="));
            let board = extract_kv_value(&flat, "board=");
            let plat_full = match (platform, board) {
                (Some(p), Some(b)) => Some(format!("{p} ({b})")),
                (Some(p), None) => Some(p),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            let remote_name = identity
                .or(ip.clone())
                .or(mac)
                .unwrap_or_else(|| "Desconhecido".into());
            let remote_if = extract_kv_value(&flat, "interface-name=");
            let inf =
                super::infer_vendor_from_metadata(&remote_name, "", plat_full.as_deref(), &[])
                    .map(|v| v.as_str().to_string());
            neighbors.push(LiveNeighbor {
                local_interface: lif,
                remote_name,
                remote_interface: remote_if,
                ip,
                platform: plat_full,
                inferred_vendor: inf,
                protocol: "MNDP".into(),
            });
        }
        return neighbors;
    }

    if matches!(
        vendor,
        Vendor::HuaweiVrp | Vendor::HuaweiOlt | Vendor::JuniperJunos | Vendor::VyOS
    ) {
        for line in output.lines() {
            let l = line.trim();
            if l.is_empty()
                || l.starts_with("Local")
                || l.starts_with("---")
                || l.starts_with("Interface")
            {
                continue;
            }
            let cols: Vec<&str> = l.split_whitespace().collect();
            if cols.len() >= 3 {
                let lif = cols[0].to_string();
                let (remote_if, remote_name) = if cols.len() >= 4 {
                    (
                        Some(cols[cols.len() - 2].to_string()),
                        cols[cols.len() - 1].to_string(),
                    )
                } else {
                    (Some(cols[2].to_string()), cols[1].to_string())
                };
                let inf = super::infer_vendor_from_metadata(&remote_name, "", None, &[])
                    .map(|v| v.as_str().to_string());
                neighbors.push(LiveNeighbor {
                    local_interface: lif,
                    remote_name,
                    remote_interface: remote_if,
                    ip: None,
                    platform: None,
                    inferred_vendor: inf,
                    protocol: "LLDP".into(),
                });
            }
        }
        return neighbors;
    }

    // Generic / Linux `ip neigh show`: "10.0.0.1 dev eth0 lladdr aa:bb:cc REACHABLE"
    for line in output.lines().take(30) {
        let l = line.trim();
        let cols: Vec<&str> = l.split_whitespace().collect();
        if cols.len() >= 3 {
            if let Some(ip_tok) = cols
                .first()
                .filter(|t| t.parse::<std::net::IpAddr>().is_ok())
            {
                let dev_pos = cols.iter().position(|c| *c == "dev");
                let ll_pos = cols.iter().position(|c| *c == "lladdr");
                let lif = dev_pos
                    .and_then(|i| cols.get(i + 1))
                    .map(|s| (*s).to_string())
                    .unwrap_or_else(|| "—".into());
                let mac = ll_pos
                    .and_then(|i| cols.get(i + 1))
                    .map(|s| (*s).to_string());
                neighbors.push(LiveNeighbor {
                    local_interface: lif,
                    remote_name: (*ip_tok).to_string(),
                    remote_interface: None,
                    ip: Some((*ip_tok).to_string()),
                    platform: mac,
                    inferred_vendor: None,
                    protocol: "ARP".into(),
                });
            }
        }
    }
    neighbors
}

pub fn collect_device_neighbors(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &Cancel,
) -> Result<DeviceNeighborsResult, String> {
    let started = Instant::now();
    with_failover_ro_ssh(
        dev,
        client_profile,
        cwd,
        cancel,
        Duration::from_secs(16),
        |sess, cand| {
            let spec = vendor_live_commands(sess.vendor);
            let mut raw = sess.run_ro(spec.neighbor_cmd, 5).unwrap_or_default();
            let mut neighbors = parse_neighbors(sess.vendor, &raw);
            if neighbors.is_empty()
                && matches!(
                    sess.vendor,
                    Vendor::CiscoIos | Vendor::CiscoIosXe | Vendor::CiscoNxos | Vendor::CiscoXr
                )
            {
                if let Some(lldp_raw) = sess.run_ro("show lldp neighbors detail", 5) {
                    let parsed = parse_neighbors(sess.vendor, &lldp_raw);
                    if !parsed.is_empty() {
                        neighbors = parsed;
                        raw = lldp_raw;
                    }
                }
            }
            let raw_excerpt = raw.lines().take(60).collect::<Vec<_>>().join("\n");
            let hostname =
                extract_hostname_from_output(&terminal::last_line(&sess.id), sess.vendor);
            Ok(DeviceNeighborsResult {
                hostname,
                device_name: dev.name.clone(),
                host: cand.host.clone(),
                vendor: cand.vendor.as_str().to_string(),
                collected_ms: started.elapsed().as_millis() as u64,
                neighbors,
                raw_excerpt,
            })
        },
    )
}

/// Where `dev` sees each of `ips`: the port its MAC is learned on when the
/// device can tell, else the interface of its ARP entry. For equipment that
/// announces no neighbors (most OLTs).
pub(super) fn locate_hosts(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cwd: &Path,
    cancel: &Cancel,
    ips: &[String],
) -> Result<Vec<(String, String)>, String> {
    with_failover_ro_ssh(
        dev,
        client_profile,
        cwd,
        cancel,
        Duration::from_secs(16),
        |sess, _| {
            let mut found = Vec::new();
            for ip in ips {
                let Some(cmd) = arp_cmd(sess.vendor, ip) else {
                    break;
                };
                let out = sess.run_ro(&cmd, 4).unwrap_or_default();
                let Some((port, mac)) = arp_entry(sess.vendor, &out, ip) else {
                    continue;
                };
                // A bridge says nothing about the cable: ask for the port.
                let physical = (sess.vendor == Vendor::MikrotikRouterOs)
                    .then(|| {
                        let q = format!(
                            "/interface bridge host print terse without-paging where mac-address={mac}"
                        );
                        let host = sess.run_ro(&q, 4)?;
                        terse_field(&host, "on-interface")
                            .or_else(|| terse_field(&host, "interface"))
                    })
                    .flatten();
                found.push((ip.clone(), physical.unwrap_or(port)));
            }
            Ok(found)
        },
    )
}

fn arp_cmd(vendor: Vendor, ip: &str) -> Option<String> {
    Some(match vendor {
        Vendor::MikrotikRouterOs => {
            format!("/ip arp print terse without-paging where address={ip}")
        }
        Vendor::CiscoIos | Vendor::CiscoIosXe | Vendor::CiscoNxos | Vendor::AristaEos => {
            format!("show ip arp {ip}")
        }
        Vendor::HuaweiVrp => format!("display arp | include {ip}"),
        Vendor::Linux | Vendor::Proxmox => format!("ip neigh show {ip}"),
        _ => return None,
    })
}

/// `key=value` of a RouterOS terse row; a value may be quoted or have spaces.
fn terse_field(out: &str, key: &str) -> Option<String> {
    out.lines()
        .find_map(|l| extract_kv_spaced(&format!(" {l}"), &format!(" {key}=")))
}

/// The interface and MAC of `ip` in an ARP answer; `None` when it is not
/// there or did not resolve.
fn arp_entry(vendor: Vendor, out: &str, ip: &str) -> Option<(String, String)> {
    if vendor == Vendor::MikrotikRouterOs {
        return Some((
            terse_field(out, "interface")?,
            terse_field(out, "mac-address")?,
        ));
    }
    let row = out
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .find(|w| w.contains(&ip) && w.iter().any(|x| is_mac(x)))?;
    let mac = row.iter().find(|x| is_mac(x))?.to_string();
    let port = if matches!(vendor, Vendor::Linux | Vendor::Proxmox) {
        row.get(row.iter().position(|w| *w == "dev")? + 1)?
    } else {
        // The interface follows the MAC, after the age, type or VLAN.
        row.iter().skip_while(|x| !is_mac(x)).skip(1).find(|w| {
            w.contains(|c: char| c.is_ascii_digit())
                && w.starts_with(|c: char| c.is_ascii_alphabetic())
                && **w != "ARPA"
                && !w.starts_with("D-")
        })?
    };
    Some((port.to_string(), mac))
}

fn is_mac(w: &str) -> bool {
    let hex = w.bytes().filter(u8::is_ascii_hexdigit).count();
    hex == 12
        && w.len() > 12
        && w.bytes()
            .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.' | b'-'))
}

#[cfg(test)]
#[test]
fn an_arp_answer_gives_the_port() {
    let ip = "192.0.2.9";
    for (vendor, out, port) in [
        (
            Vendor::MikrotikRouterOs,
            " 0 DC address=192.0.2.9 mac-address=02:00:00:00:00:09 interface=bridge gerencia published=no",
            "bridge gerencia",
        ),
        (
            Vendor::MikrotikRouterOs,
            " 0 DC address=192.0.2.9 mac-address=02:00:00:00:00:09 interface=\"vlan 10\" published=no",
            "vlan 10",
        ),
        (
            Vendor::CiscoIos,
            "Protocol  Address  Age (min)  Hardware Addr   Type   Interface\nInternet  192.0.2.9  12   0200.0000.0009  ARPA   Vlan10",
            "Vlan10",
        ),
        (
            Vendor::HuaweiVrp,
            "192.0.2.9       0200-0000-0009  18        D-0         GE0/0/2",
            "GE0/0/2",
        ),
        (
            Vendor::Linux,
            "192.0.2.9 dev eth0 lladdr 02:00:00:00:00:09 REACHABLE",
            "eth0",
        ),
    ] {
        assert_eq!(arp_entry(vendor, out, ip).unwrap().0, port, "{out}");
    }
    assert!(arp_entry(Vendor::Linux, "192.0.2.9 dev eth0 FAILED", ip).is_none());
    assert!(arp_entry(Vendor::CiscoIos, "Internet 192.0.2.9 0 Incomplete ARPA", ip).is_none());
    assert_eq!(
        terse_field(
            " 0 D mac-address=02:00:00:00:00:09 on-interface=sfp1 bridge=b",
            "on-interface"
        )
        .as_deref(),
        Some("sfp1")
    );
}

pub fn device_backup_dir(backups_root: &Path, dev: &DeviceEntry) -> std::path::PathBuf {
    let client_dir =
        super::probe::sanitize_path_component(dev.client.as_deref().unwrap_or("geral"));
    let dev_dir = super::probe::sanitize_path_component(&dev.name);
    backups_root.join(client_dir).join(dev_dir)
}

pub fn backup_device_now(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    backups_root: &Path,
    cwd: &Path,
    cancel: &Cancel,
) -> Result<DeviceBackupResult, String> {
    let started = Instant::now();
    let dir = device_backup_dir(backups_root, dev);
    let had_previous = dir.join("latest.cfg").is_file();

    with_failover_ro_ssh(
        dev,
        client_profile,
        cwd,
        cancel,
        Duration::from_secs(28),
        |sess, cand| {
            let cmd = super::probe::default_backup_command_for_vendor(Some(sess.vendor.as_str()));
            let cfg_out = sess.run_backup_capture(cmd, 20)?;
            super::probe::validate_backup_output(&cfg_out).map_err(|e| e.to_string())?;
            let (latest_path, history_path, diff_text) =
                super::probe::write_validated_backup(&dir, &cfg_out, Some(sess.vendor))
                    .map_err(|e| format!("Falha ao gravar backup: {e}"))?;
            let changed = had_previous && !diff_text.starts_with("Sem diferença");
            Ok(DeviceBackupResult {
                device_name: dev.name.clone(),
                host: cand.host.clone(),
                saved_path: latest_path.display().to_string(),
                history_path: history_path.display().to_string(),
                bytes: cfg_out.len(),
                line_count: cfg_out.lines().count(),
                had_previous,
                changed,
                diff_text,
                collected_ms: started.elapsed().as_millis() as u64,
            })
        },
    )
}

pub fn diff_device_against_last_backup(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    backups_root: &Path,
    cwd: &Path,
    cancel: &Cancel,
) -> Result<DeviceBackupDiffResult, String> {
    let started = Instant::now();
    let latest_path = device_backup_dir(backups_root, dev).join("latest.cfg");
    let previous = std::fs::read_to_string(&latest_path).map_err(|_| {
        "Nenhum backup anterior encontrado ainda. Clique em \"Backup agora\" para criar o baseline.".to_string()
    })?;
    let previous_modified_unix = std::fs::metadata(&latest_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);

    with_failover_ro_ssh(
        dev,
        client_profile,
        cwd,
        cancel,
        Duration::from_secs(26),
        |sess, _cand| {
            let cmd = super::probe::default_backup_command_for_vendor(Some(sess.vendor.as_str()));
            let current = sess.run_backup_capture(cmd, 20)?;
            super::probe::validate_backup_output(&current).map_err(|e| e.to_string())?;
            let diff_text =
                super::compute_hierarchical_net_diff(&previous, &current, Some(sess.vendor), true);
            let added_lines = diff_text
                .lines()
                .filter(|l| l.trim_start().starts_with("+ "))
                .count();
            let removed_lines = diff_text
                .lines()
                .filter(|l| l.trim_start().starts_with("- "))
                .count();
            let changed = added_lines > 0 || removed_lines > 0;
            Ok(DeviceBackupDiffResult {
                device_name: dev.name.clone(),
                host: dev.host.clone(),
                previous_path: latest_path.display().to_string(),
                previous_modified_unix,
                changed,
                added_lines,
                removed_lines,
                diff_text,
                collected_ms: started.elapsed().as_millis() as u64,
            })
        },
    )
}

pub fn collect_fleet_device_snapshot(
    dev: &DeviceEntry,
    client_profile: Option<&ClientProfile>,
    cancel: &Cancel,
) -> FleetDeviceSnapshot {
    let mut alerts = Vec::new();
    let mut chosen: Option<(DeviceEntry, Option<String>, Option<u64>)> = None;
    for (fb_label, cand) in dev.access_candidates() {
        if cancel.is_cancelled() {
            break;
        }
        if cand.transport == DeviceTransport::Serial || cand.host.trim().is_empty() {
            continue;
        }
        let eff_port = if cand.port == 0 {
            match cand.transport {
                DeviceTransport::Telnet => 23,
                _ => 22,
            }
        } else {
            cand.port
        };
        let has_jump = cand
            .jump_host
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if has_jump {
            if chosen.is_none() {
                chosen = Some((cand, Some("via jump".into()), None));
            }
            continue;
        }
        let t0 = Instant::now();
        if tcp_reachable_quickly(cand.host.trim(), eff_port, Duration::from_millis(1500)) {
            let rtt = t0.elapsed().as_millis().max(1) as u64;
            let path_lbl = fb_label.unwrap_or_else(|| format!("{}:{eff_port}", cand.host));
            chosen = Some((cand, Some(path_lbl), Some(rtt)));
            break;
        }
    }

    let (target_dev, active_path, rtt_ms) = match chosen {
        Some(v) => (v.0, v.1, v.2),
        None => {
            alerts.push("Inacessível".into());
            return FleetDeviceSnapshot {
                name: dev.name.clone(),
                host: dev.host.clone(),
                port: dev.port,
                vendor: dev.vendor.as_str().to_string(),
                role: dev.role.as_str().to_string(),
                reachable: false,
                rtt_ms: None,
                active_path: None,
                detected_os: None,
                uptime: None,
                cpu_pct: None,
                mem_pct: None,
                up_interfaces: 0,
                total_interfaces: 0,
                alerts,
            };
        }
    };

    let reachable = rtt_ms.is_some();
    let mut detected_os = None;
    let mut uptime = None;
    let mut cpu_pct = None;
    let mut mem_pct = None;
    let mut up_interfaces = 0usize;
    let mut total_interfaces = 0usize;

    let has_jump = target_dev
        .jump_host
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if reachable && !has_jump && !cancel.is_cancelled() {
        let snmp = collect_via_snmp(&target_dev, client_profile, None, cancel);
        if snmp.status.active {
            detected_os = snmp.system.os;
            uptime = snmp.system.uptime;
            cpu_pct = snmp.system.cpu_pct;
            mem_pct = snmp.system.mem_pct;
            total_interfaces = snmp.interfaces.len();
            up_interfaces = snmp.interfaces.iter().filter(|i| i.oper_up).count();
            let admin_down_links = snmp
                .interfaces
                .iter()
                .filter(|i| i.admin_up && !i.oper_up && is_uplink_keyword(&i.name))
                .count();
            if admin_down_links > 0 {
                alerts.push(format!("{admin_down_links} link(s) caído(s)"));
            }
        }
    } else if has_jump {
        alerts.push("Atrás de jump host".into());
    }

    if let Some(c) = cpu_pct {
        if c >= 85 {
            alerts.push(format!("CPU {c}%"));
        }
    }

    FleetDeviceSnapshot {
        name: dev.name.clone(),
        host: target_dev.host,
        port: target_dev.port,
        vendor: target_dev.vendor.as_str().to_string(),
        role: target_dev.role.as_str().to_string(),
        reachable,
        rtt_ms,
        active_path,
        detected_os,
        uptime,
        cpu_pct,
        mem_pct,
        up_interfaces,
        total_interfaces,
        alerts,
    }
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
GigabitEthernet0/0/0   1.2.10.2      YES NVRAM  up                    up
GigabitEthernet0/0/1   1.2.20.2      YES NVRAM  up                    down
GigabitEthernet0/0/2   10.10.0.1       YES NVRAM  up                    up";
        let desc = "\
Interface                      Status         Protocol Description
Gi0/0/0                        up             up       LINK VIVO DEDICADO
Gi0/0/1                        up             down     LINK CLARO BACKUP
Gi0/0/2                        up             up       LAN CLIENTES";
        let route = "*   1.2.10.1, from 1.2.10.1, via GigabitEthernet0/0/0";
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
        let alerts = build_alerts(&uplinks, &[], &[], &inet, None, &LiveSystemInfo::default());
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
BGP router identifier 1.2.10.2, local AS number 265990
Neighbor        V           AS MsgRcvd MsgSent   TblVer  InQ OutQ Up/Down  State/PfxRcd
1.2.11.1       4        26599  451230  110023  9100000    0    0 3d12h      925000
1.2.22.2       4        28100       0       0        1    0    0 never    Idle";
        let bgp = parse_bgp_summary(Vendor::CiscoIosXe, cisco_bgp).unwrap();
        assert_eq!(bgp.local_as, Some(265990));
        assert_eq!(bgp.total_peers, 2);
        assert_eq!(bgp.established_peers, 1);
        assert_eq!(bgp.total_prefixes_received, 925000);

        let mk_bgp = "0 E name=\"ptt-sp\" remote.address=1.2.16.253 remote.as=26162 uptime=4w1d prefix-count=245000";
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
            let mut cmds = vec![
                spec.ping_cmd,
                spec.if_cmd,
                spec.route_cmd,
                spec.log_cmd,
                spec.neighbor_cmd,
            ];
            cmds.extend(spec.if_desc_cmd);
            cmds.extend(spec.bgp_cmd);
            cmds.extend(spec.snmp_cmd);
            cmds.extend(spec.ddm_cmd);
            cmds.extend(spec.pppoe_cmd);
            for cmd in cmds {
                assert_eq!(
                    classify_network_command(v, cmd),
                    NetCmdRisk::ReadOnly,
                    "vendor {v:?} command `{cmd}` MUST be ReadOnly"
                );
            }
            let tr = traceroute_cmd_for_vendor(v, "1.1.1.1");
            assert_eq!(
                classify_network_command(v, &tr),
                NetCmdRisk::ReadOnly,
                "vendor {v:?} traceroute `{tr}` MUST be ReadOnly"
            );
        }
    }

    #[test]
    fn parses_optics_ddm_across_vendors_and_raises_degraded_alert() {
        let cisco_tx = "\
Port       Temp   Voltage  Current   Optical Tx Power   Optical Rx Power
Te0/0/0    38.5    3.29    25.4        -2.3               -25.2
Te0/0/1    41.0    3.30    28.1        -1.9               -8.4";
        let optics = parse_optics(Vendor::CiscoIosXe, cisco_tx);
        assert_eq!(optics.len(), 2);
        assert_eq!(optics[0].interface, "Te0/0/0");
        assert_eq!(optics[0].status, "warn");
        assert_eq!(optics[0].rx_dbm, Some(-25.2));
        assert_eq!(optics[1].status, "ok");

        let mk_tx = "interface: sfp-sfpplus1\n  sfp-temperature: 42\n  sfp-tx-power: -2.1\n  sfp-rx-power: -28.4\n";
        let mk_optics = parse_optics(Vendor::MikrotikRouterOs, mk_tx);
        assert_eq!(mk_optics.len(), 1);
        assert_eq!(mk_optics[0].status, "danger");

        let alerts = build_alerts(
            &[],
            &[],
            &mk_optics,
            &LiveInternetCheck::default(),
            None,
            &LiveSystemInfo::default(),
        );
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].severity, "danger");
        assert!(alerts[0].title.contains("sfp-sfpplus1"));
    }

    #[test]
    fn parses_neighbors_and_infers_vendors() {
        let cdp = "\
-------------------------
Device ID: BNG-CORE.ALPHA
Entry address(es):
  IP address: 172.25.254.1
Platform: cisco ASR1001-X,  Capabilities: Router
Interface: GigabitEthernet0/1,  Port ID (outgoing port): TenGigabitEthernet0/0/0
-------------------------";
        let c_n = parse_neighbors(Vendor::CiscoIosXe, cdp);
        assert_eq!(c_n.len(), 1);
        assert_eq!(c_n[0].remote_name, "BNG-CORE.ALPHA");
        assert_eq!(c_n[0].ip.as_deref(), Some("172.25.254.1"));
        assert_eq!(c_n[0].local_interface, "GigabitEthernet0/1");
        assert_eq!(
            c_n[0].remote_interface.as_deref(),
            Some("TenGigabitEthernet0/0/0")
        );
        assert_eq!(c_n[0].protocol, "CDP");
        assert!(c_n[0]
            .inferred_vendor
            .as_deref()
            .unwrap_or("")
            .starts_with("cisco"));

        let mndp = "interface=ether5 address=10.250.62.2 mac-address=AA:BB:CC:DD:EE:FF identity=\"MK-CANTAGALO\" platform=\"MikroTik\" version=\"6.49.10\" board=\"RB3011\"\n\n";
        let m_n = parse_neighbors(Vendor::MikrotikRouterOs, mndp);
        assert_eq!(m_n.len(), 1);
        assert_eq!(m_n[0].remote_name, "MK-CANTAGALO");
        assert_eq!(
            m_n[0].inferred_vendor.as_deref(),
            Some("mikrotik_router_os")
        );
        assert_eq!(m_n[0].protocol, "MNDP");
    }

    #[test]
    fn traceroute_target_validation_and_parsing() {
        assert!(validate_traceroute_target("1.1.1.1").is_ok());
        assert!(validate_traceroute_target("dns.google").is_ok());
        assert!(validate_traceroute_target("1.1.1.1; rm -rf /").is_err());
        assert!(validate_traceroute_target("-n").is_err());

        let tr = " 1  10.170.1.97  1.4 ms  1.2 ms\n 2  * * *\n 3  1.1.1.1  14.8 ms";
        let hops = parse_traceroute(tr);
        assert_eq!(hops.len(), 3);
        assert_eq!(hops[0].ip.as_deref(), Some("10.170.1.97"));
        assert_eq!(hops[0].rtt_ms, Some(1.4));
        assert_eq!(hops[1].ip, None);
        assert_eq!(hops[2].hop, 3);
    }

    #[test]
    fn parses_pppoe_summary_and_heuristic_log_analysis() {
        let cisco_pppoe = "Total active PPPoE sessions: 1420\nPPPoE sessions on VT1: 1420";
        let (cnt, _) = parse_pppoe_summary(Vendor::CiscoIosXe, cisco_pppoe);
        assert_eq!(cnt, Some(1420));

        let (mk_cnt, _) = parse_pppoe_summary(Vendor::MikrotikRouterOs, "645");
        assert_eq!(mk_cnt, Some(645));

        let bad_logs = vec![
            "%BGP-5-ADJCHANGE: neighbor 1.2.11.1 Down BGP Notification".into(),
            "%LINK-3-UPDOWN: Interface Te0/0/0, changed state to down".into(),
        ];
        let (sev, highlights) = heuristic_analyze_logs(&bad_logs);
        assert_eq!(sev, "danger");
        assert!(highlights.iter().any(|h| h.contains("BGP")));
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
