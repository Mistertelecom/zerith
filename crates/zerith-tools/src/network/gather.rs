//! Collects the topology of a client by itself: each device is asked for its
//! neighbors (CDP, LLDP, MNDP) at the same time, and the inventory adds how
//! each one is reached. Runs only inside a request; nothing is polled.

use super::live::{collect_device_neighbors, locate_hosts, LiveNeighbor};
use super::*;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Instant;

const AT_ONCE: usize = 6;
/// Sessions through the same jump host: more than this and sshd refuses.
const PER_JUMP: usize = 3;
const MAX_DEVICES: usize = 60;

pub(crate) struct Gathered {
    pub devices: Vec<String>,
    /// `{kind, from, to, local_if, remote_if}` for `topology_build`.
    pub links: Vec<Value>,
    /// Device and why it did not answer.
    pub silent: BTreeMap<String, String>,
    /// Answered, but nothing says where it is connected.
    pub loose: Vec<String>,
    pub secs: f32,
}

/// The inventory devices `args` names (`devices`, or all of `client`), or
/// `None` when the call brings its own data.
pub(crate) fn wanted(args: &Value, ctx: &CallCtx<'_>) -> Option<Vec<DeviceEntry>> {
    let own = [
        "lldp", "cdp", "bgp", "ospf", "rf_links", "output", "outputs", "links",
    ];
    if own
        .iter()
        .any(|k| args.get(k).is_some_and(|v| !v.is_null()))
    {
        return None;
    }
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let all = load_inventory(ctx.workspace, Some(&root)).ok()?;
    let client = opt_str(args, "client");
    let names = str_list(args, "devices");
    let found: Vec<DeviceEntry> = if names.is_empty() {
        let client = client?;
        all.into_iter()
            .filter(|d| {
                d.client
                    .as_deref()
                    .is_some_and(|c| c.trim().eq_ignore_ascii_case(client))
            })
            .collect()
    } else {
        names
            .iter()
            .filter_map(|n| find_inventory_device(&all, n, client).ok())
            .collect()
    };
    (!found.is_empty()).then_some(found)
}

pub(crate) fn gather(
    devices: Vec<DeviceEntry>,
    ctx: &CallCtx<'_>,
    exec: &Exec<'_>,
) -> Result<Gathered> {
    if devices.len() > MAX_DEVICES {
        return Err(ToolError::BadArguments(format!(
            "{} equipamentos: informe até {MAX_DEVICES} em `devices`",
            devices.len()
        )));
    }
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let clients = load_client_profiles(ctx.workspace, Some(&root)).unwrap_or_default();
    let mut up = std::collections::BTreeSet::new();
    for dev in &devices {
        let Some(vpn) = dev.vpn.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
            continue;
        };
        let profiles = list_wireguard_profiles(ctx.workspace, Some(&root));
        if up.insert(vpn.to_string())
            && endpoint_needs_vpn(dev, &profiles, &system_wireguard_tunnels()).0
        {
            ensure_exclusive_wireguard_vpn(vpn, ctx.workspace, &root).map_err(ToolError::Failed)?;
        }
    }
    let profile = |d: &DeviceEntry| {
        let name = d.client.as_deref()?.trim();
        clients
            .iter()
            .find(|c| c.name.trim().eq_ignore_ascii_case(name))
    };
    gather_with(
        devices,
        exec,
        |d| {
            collect_device_neighbors(d, profile(d), ctx.workspace, exec.cancel)
                .map(|r| (r.hostname, r.neighbors))
        },
        |d, ips| locate_hosts(d, profile(d), ctx.workspace, exec.cancel, ips).unwrap_or_default(),
    )
}

/// What the device calls itself and the neighbors it sees, or why not.
type Answer = std::result::Result<(Option<String>, Vec<LiveNeighbor>), String>;

fn jump_of(d: &DeviceEntry) -> Option<String> {
    let jump = d.jump_host.as_deref()?.trim();
    (!jump.is_empty()).then(|| parse_jump_host_target(jump).1)
}

/// `f` on every device at the same time, within the limits; a device not
/// reached before the time ran out is left out.
fn each<T: Send>(
    devices: &[&DeviceEntry],
    exec: &Exec<'_>,
    f: impl Fn(&DeviceEntry) -> T + Sync,
) -> BTreeMap<usize, T> {
    // What is left, and how many run through each jump host.
    let queue = Mutex::new((
        (0..devices.len()).collect::<Vec<usize>>(),
        HashMap::<String, usize>::new(),
    ));
    let answers: Mutex<BTreeMap<usize, T>> = Mutex::new(BTreeMap::new());
    let next = |done: Option<&str>| {
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = done.and_then(|j| q.1.get_mut(j)) {
            *n -= 1;
        }
        let free = q.0.iter().position(|i| {
            jump_of(devices[*i]).is_none_or(|j| q.1.get(&j).is_none_or(|n| *n < PER_JUMP))
        });
        let next = free.map(|at| q.0.remove(at));
        if let Some(j) = next.and_then(|i| jump_of(devices[i])) {
            *q.1.entry(j).or_default() += 1;
        }
        (next, q.0.is_empty())
    };
    std::thread::scope(|s| {
        for _ in 0..AT_ONCE.min(devices.len()) {
            s.spawn(|| {
                let mut done: Option<String> = None;
                while exec.check().is_ok() {
                    match next(done.take().as_deref()) {
                        (Some(i), _) => {
                            let answer = f(devices[i]);
                            answers
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(i, answer);
                            done = jump_of(devices[i]);
                        }
                        (None, true) => break,
                        // Only devices behind a busy jump host are left.
                        (None, false) => std::thread::sleep(Duration::from_millis(50)),
                    }
                }
            });
        }
    });
    answers.into_inner().unwrap_or_else(|e| e.into_inner())
}

fn gather_with(
    devices: Vec<DeviceEntry>,
    exec: &Exec<'_>,
    collect: impl Fn(&DeviceEntry) -> Answer + Sync,
    locate: impl Fn(&DeviceEntry, &[String]) -> Vec<(String, String)> + Sync,
) -> Result<Gathered> {
    let started = Instant::now();
    let all: Vec<&DeviceEntry> = devices.iter().collect();
    let mut answers = each(&all, exec, collect);
    if exec.cancel.is_cancelled() {
        exec.check()?;
    }
    // A neighbor announces its hostname; the inventory has its own name.
    let called: HashMap<String, String> = answers
        .iter()
        .filter_map(|(i, a)| {
            let own = a.as_ref().ok()?.0.as_ref()?;
            Some((own.to_lowercase(), devices[*i].name.clone()))
        })
        .collect();
    let known = |name: &str, ip: Option<&str>| {
        let short = |s: &str| s.split('.').next().unwrap_or(s).trim().to_lowercase();
        devices
            .iter()
            .find(|d| {
                ip.is_some_and(|ip| d.host.trim() == ip)
                    || d.host.trim() == name.trim()
                    || short(&d.name) == short(name)
            })
            .map(|d| d.name.clone())
            .or_else(|| called.get(&name.trim().to_lowercase()).cloned())
            .unwrap_or_else(|| name.trim().to_string())
    };
    let (mut links, mut silent) = (Vec::<Value>::new(), BTreeMap::new());
    let mut seen = std::collections::HashSet::new();
    for (i, dev) in devices.iter().enumerate() {
        match answers.remove(&i) {
            Some(Ok((_, neighbors))) => {
                // ARP says who talked, not who is connected.
                for n in neighbors.iter().filter(|n| n.protocol != "ARP") {
                    let to = known(&n.remote_name, n.ip.as_deref());
                    if to.is_empty() || to == dev.name {
                        continue;
                    }
                    // The same cable, told by both ends.
                    let pair = if dev.name < to {
                        (dev.name.clone(), to.clone())
                    } else {
                        (to.clone(), dev.name.clone())
                    };
                    let mut ends = [
                        port(&n.local_interface),
                        port(n.remote_interface.as_deref().unwrap_or("")),
                    ];
                    ends.sort();
                    if !seen.insert((pair, ends)) {
                        continue;
                    }
                    links.push(json!({
                        "kind": n.protocol.to_lowercase(),
                        "from": dev.name,
                        "to": to,
                        // RouterOS adds the bridge: `sfp1,bridge1`.
                        "local_if": n.local_interface.split(',').next(),
                        "remote_if": n.remote_interface,
                    }));
                }
            }
            Some(Err(why)) => {
                let why = zerith_security::redact_exact(why.lines().next().unwrap_or("").trim());
                silent.insert(dev.name.clone(), why);
            }
            None => {
                silent.insert(dev.name.clone(), "sem tempo para consultar".into());
            }
        }
    }
    one_line_per_cable(&mut links);
    // Whoever no neighbor named (an OLT announces nothing): the others say on
    // which port they see its address.
    let alone: Vec<(&DeviceEntry, String)> = devices
        .iter()
        .filter(|d| {
            !links
                .iter()
                .any(|l| l["from"] == d.name || l["to"] == d.name)
        })
        .filter_map(|d| Some((d, extract_host_ip(&d.host)?.to_string())))
        .collect();
    let asked: Vec<&DeviceEntry> = devices
        .iter()
        .filter(|d| !silent.contains_key(&d.name))
        .collect();
    if !alone.is_empty() && !asked.is_empty() {
        let ips: Vec<String> = alone.iter().map(|(_, ip)| ip.clone()).collect();
        for (i, seen) in each(&asked, exec, |d| locate(d, &ips)) {
            let from = &asked[i].name;
            for (ip, port) in seen {
                for (dev, _) in alone.iter().filter(|(d, a)| *a == ip && d.name != *from) {
                    links.push(
                        json!({"kind": "arp", "from": from, "to": dev.name, "local_if": port}),
                    );
                }
            }
        }
    }
    for dev in &devices {
        if let Some(jump) = jump_of(dev) {
            let from = known(&jump, Some(&jump));
            if from != dev.name {
                links.push(json!({"kind": "acesso", "from": from, "to": dev.name}));
            }
        }
    }
    let loose = devices
        .iter()
        .filter(|d| {
            !silent.contains_key(&d.name)
                && !links
                    .iter()
                    .any(|l| l["from"] == d.name || l["to"] == d.name)
        })
        .map(|d| d.name.clone())
        .collect();
    Ok(Gathered {
        loose,
        devices: devices.iter().map(|d| d.name.clone()).collect(),
        links,
        silent,
        secs: started.elapsed().as_secs_f32(),
    })
}

/// The same two devices see each other on the cable and on each VLAN over it,
/// and each end tells it: the ports stay, the VLANs go, and two ends of one
/// cable become one line.
fn one_line_per_cable(links: &mut Vec<Value>) {
    let same = |a: &Value, b: &Value| a["from"] == b["from"] && a["to"] == b["to"];
    let all = links.clone();
    links.retain(|l| {
        physical(l["local_if"].as_str().unwrap_or(""))
            || !all
                .iter()
                .any(|o| same(l, o) && physical(o["local_if"].as_str().unwrap_or("")))
    });
    let mut i = 0;
    while i < links.len() {
        let l = links[i].clone();
        let back: Vec<usize> = (i + 1..links.len())
            .filter(|j| links[*j]["from"] == l["to"] && links[*j]["to"] == l["from"])
            .collect();
        if let ([j], 1) = (
            back.as_slice(),
            links.iter().filter(|o| same(o, &l)).count(),
        ) {
            links[i]["remote_if"] = links.remove(*j)["local_if"].clone();
        }
        i += 1;
    }
}

/// `sfp-sfpplus1`, `ether5`, `Gi0/1`: a port, not a VLAN, bridge or tunnel.
fn physical(name: &str) -> bool {
    let low = name.to_lowercase();
    // A renamed VLAN can start the same way: `GERENCIA SWITCH 80`.
    let renamed = low.contains(' ')
        || low
            .strip_prefix("ge")
            .is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_digit() || c == '-'));
    low.contains(|c: char| c.is_ascii_digit())
        && !renamed
        && !low.contains('.')
        && [
            "sfp", "ether", "qsfp", "combo", "wlan", "wifi", "gi", "te", "fa", "hu", "ge", "xge",
            "10ge", "25ge", "40ge", "100ge", "eth", "et-", "xe-", "eno", "ens", "enp",
        ]
        .iter()
        .any(|p| low.starts_with(p))
}

/// `GigabitEthernet0/1` and `Gi0/1` are one port: letters cut to two.
fn port(name: &str) -> String {
    let name = name.trim().to_lowercase().replace(' ', "");
    let at = name
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(name.len());
    let kind: String = name[..at].chars().take(2).collect();
    format!("{kind}{}", &name[at..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn neighbor(local: &str, name: &str, remote: &str, ip: Option<&str>) -> LiveNeighbor {
        LiveNeighbor {
            local_interface: local.into(),
            remote_name: name.into(),
            remote_interface: Some(remote.into()),
            ip: ip.map(str::to_string),
            protocol: "LLDP".into(),
            ..Default::default()
        }
    }

    /// Six devices, 400 ms each, one that never answers in time: the map
    /// comes in the time of the slowest, and says who is missing.
    #[test]
    fn six_devices_take_the_time_of_the_slowest() {
        let cancel = zerith_providers::Cancel::default();
        let host = crate::Host::default();
        let exec = Exec {
            cancel: &cancel,
            deadline: Instant::now() + Duration::from_secs(20),
            timeout: Duration::from_secs(20),
            host: &host,
        };
        let devices: Vec<DeviceEntry> = (1..=6)
            .map(|i| DeviceEntry {
                name: format!("sw-{i}"),
                host: format!("192.0.2.{i}"),
                jump_host: (i > 4).then(|| "noc@192.0.2.1:22".to_string()),
                ..Default::default()
            })
            .collect();
        let running = Mutex::new((0usize, 0usize));
        let got = gather_with(
            devices.clone(),
            &exec,
            |d| {
                {
                    let mut r = running.lock().unwrap();
                    r.0 += 1;
                    r.1 = r.1.max(r.0);
                }
                std::thread::sleep(Duration::from_millis(if d.name == "sw-6" {
                    900
                } else {
                    400
                }));
                running.lock().unwrap().0 -= 1;
                match d.name.as_str() {
                    "sw-1" => Ok((
                        Some("CORE-1".into()),
                        vec![
                            neighbor("Gi0/2", "SW-2.example.net", "Gi0/1", None),
                            neighbor("Gi0/3", "outro-nome", "Gi0/1", Some("192.0.2.3")),
                            // The same cable again, as a VLAN on it.
                            neighbor("vlan 10 noc", "sw-2", "vlan10", None),
                        ],
                    )),
                    "sw-2" => Ok((
                        None,
                        vec![
                            neighbor("GigabitEthernet0/1", "core-1", "bridge1", None),
                            neighbor("Gi0/9", "vizinho-de-fora", "ge-0/0/1", None),
                        ],
                    )),
                    "sw-6" => Err("sem resposta em 16s".into()),
                    _ => Ok((None, vec![])),
                }
            },
            |d, ips| {
                // Only who nobody named is looked for, and only who answered is asked.
                assert_eq!(ips, ["192.0.2.4", "192.0.2.5", "192.0.2.6"]);
                assert_ne!(d.name, "sw-6");
                if d.name == "sw-2" {
                    vec![("192.0.2.4".into(), "ether5".into())]
                } else {
                    vec![]
                }
            },
        )
        .unwrap();
        println!(
            "MEDIDA topologia: 6 equipamentos em {:.2}s (soma 2.90s), {} por vez",
            got.secs,
            running.lock().unwrap().1
        );
        assert!(got.secs < 1.6, "{}", got.secs);
        assert_eq!(got.silent.keys().collect::<Vec<_>>(), ["sw-6"]);
        let links: Vec<String> = got
            .links
            .iter()
            .map(|l| {
                let s = |k: &str| l[k].as_str().unwrap().to_string();
                format!("{} {} {}", s("kind"), s("from"), s("to"))
            })
            .collect();
        assert_eq!(
            links,
            [
                "lldp sw-1 sw-2",
                "lldp sw-1 sw-3",
                "lldp sw-2 vizinho-de-fora",
                "arp sw-2 sw-4",
                "acesso sw-1 sw-5",
                "acesso sw-1 sw-6",
            ]
        );

        assert_eq!(got.links[0]["remote_if"], "GigabitEthernet0/1");
        for (name, is) in [
            ("sfp-sfpplus1", true),
            ("GE0/0/2", true),
            ("GigabitEthernet0/1", true),
            ("GERENCIA80", false),
            ("ether1.100", false),
            ("vlan100", false),
        ] {
            assert_eq!(physical(name), is, "{name}");
        }

        // Never more than three sessions through one jump host.
        let behind: Vec<DeviceEntry> = devices
            .into_iter()
            .map(|mut d| {
                d.jump_host = Some("noc@198.51.100.1".into());
                d
            })
            .collect();
        *running.lock().unwrap() = (0, 0);
        let got = gather_with(
            behind,
            &exec,
            |_| {
                let now = {
                    let mut r = running.lock().unwrap();
                    r.0 += 1;
                    r.1 = r.1.max(r.0);
                    r.0
                };
                std::thread::sleep(Duration::from_millis(100));
                running.lock().unwrap().0 -= 1;
                assert!(now <= PER_JUMP);
                Ok((None, vec![]))
            },
            |_, _| vec![],
        )
        .unwrap();
        assert!(got.silent.is_empty());
        assert_eq!(running.lock().unwrap().1, PER_JUMP);
    }
}
