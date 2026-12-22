//! Whether a change can cost access to the device, or take down both sides of
//! a redundancy.
//!
//! Only positive evidence asks: the command has to name the address,
//! interface, service or user this session came in through. What cannot be
//! tied to them is left to the rules that already exist, so a VLAN or an
//! interface the Zerith has nothing to do with is changed without a question.
//!
//! The management interface is learned from output the session already read
//! (`show ip interface brief`, `/ip address print`, `ip -br addr`), with no
//! extra command.
//!
//! ponytail: a physical port that carries the management VLAN is not traced
//! to it; the `mudanca-segura` skill still has the model follow that path.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use super::{classify_network_command, NetCmdRisk, RedundancyGroup, Vendor};
use crate::terminal::TerminalSnapshot;

/// The way into the device that the session depends on.
#[derive(Debug, Default, Clone)]
pub(crate) struct Access {
    pub ip: Option<String>,
    pub interfaces: Vec<String>,
    pub user: Option<String>,
    /// `ssh` or `telnet`.
    pub service: Option<String>,
}

#[derive(Default)]
struct Session {
    access_interfaces: Vec<String>,
    /// `interface X` of the configuration block open now.
    block: Option<String>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    /// `(device, interface)` turned down by commands already run.
    down: HashSet<(String, String)>,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Lowercase words with quotes and `[find ...]` brackets taken apart.
fn words(cmd: &str) -> Vec<String> {
    cmd.to_ascii_lowercase()
        .replace(['[', ']', '"', '\'', '{', '}'], " ")
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// `gi0/0`, `ether1`, `vlanif100`, `sfp-sfpplus1`, `eth0.10`, `vmbr0`, `wan`.
fn looks_like_interface(word: &str) -> bool {
    const NAMES: &[&str] = &[
        "gi",
        "gigabitethernet",
        "te",
        "tengigabitethernet",
        "fa",
        "fastethernet",
        "xge",
        "xgigabitethernet",
        "eth",
        "ether",
        "sfp",
        "sfp-sfpplus",
        "sfpplus",
        "qsfp",
        "vlan",
        "vlanif",
        "bridge",
        "br",
        "br-lan",
        "bond",
        "bonding",
        "po",
        "port-channel",
        "eth-trunk",
        "vmbr",
        "ens",
        "enp",
        "eno",
        "wlan",
        "wg",
        "pppoe",
        "loopback",
        "lo",
        "meth",
        "mgmt",
        "management",
        "serial",
        "tunnel",
        "ge",
        "xe",
        "et",
        "irb",
        "ae",
    ];
    let cut = word
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(word.len());
    let (name, rest) = word.split_at(cut);
    let name = name.trim_end_matches(['-', '_']);
    NAMES.contains(&name)
        && (rest.is_empty() && matches!(name, "mgmt" | "management")
            || !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/.:-_".contains(c)))
}

/// `gi0/0` and `GigabitEthernet0/0` are one port; `ether1` and `ether10` not.
fn same_interface(a: &str, b: &str) -> bool {
    let split = |s: &str| {
        let cut = s.find(|c: char| c.is_ascii_digit()).unwrap_or(s.len());
        (s[..cut].to_string(), s[cut..].to_string())
    };
    let ((an, ar), (bn, br)) = (split(a), split(b));
    if ar.is_empty() || br.is_empty() {
        return a == b;
    }
    ar == br && (an.starts_with(&bn) || bn.starts_with(&an))
}

/// `ip` as a whole address in `text`, not the start of a longer one.
fn mentions_ip(text: &str, ip: &str) -> bool {
    text.match_indices(ip).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + ip.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_digit() || c == '.')
            && !after.is_some_and(|c| c.is_ascii_digit() || c == '.')
    })
}

/// The interface named by `interface X`, `interface vlan 100` or
/// `interface GigabitEthernet 0/0`.
fn block_interface(w: &[String]) -> Option<String> {
    if !matches!(w.first()?.as_str(), "interface" | "int") {
        return None;
    }
    let first = w.get(1)?;
    Some(match w.get(2) {
        Some(n) if n.starts_with(|c: char| c.is_ascii_digit()) => format!("{first}{n}"),
        _ => first.clone(),
    })
}

/// What one command takes down or takes away.
#[derive(Default)]
struct Effect {
    /// Interfaces disabled or removed.
    down: Vec<String>,
    /// Interfaces brought back.
    up: Vec<String>,
    /// Why this alone can cost access.
    access: Option<String>,
}

/// Interfaces named after a RouterOS verb: `disable ether1,ether2`,
/// `[find name=ether1]`, `numbers=ether1`.
fn named_interfaces(w: &[String]) -> Vec<String> {
    w.iter()
        .flat_map(|x| {
            let x = x
                .strip_prefix("name=")
                .or_else(|| x.strip_prefix("default-name="))
                .or_else(|| x.strip_prefix("interface="))
                .or_else(|| x.strip_prefix("numbers="))
                .unwrap_or(x);
            x.split(',').map(str::to_string).collect::<Vec<_>>()
        })
        .filter(|x| looks_like_interface(x))
        .collect()
}

fn effect(vendor: Vendor, cmd: &str, block: Option<&str>, access: &Access) -> Effect {
    let mut e = Effect::default();
    let mut w = words(cmd);
    if w.first().is_some_and(|x| x == "sudo" || x == "do") {
        w.remove(0);
    }
    if w.is_empty() {
        return e;
    }
    // RouterOS v7 also writes `/ip/address/remove`.
    if vendor == Vendor::MikrotikRouterOs && w[0].starts_with('/') {
        let head: Vec<String> = w[0]
            .split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        w.splice(0..1, head);
        w[0].insert(0, '/');
    }
    let line = w.join(" ");
    let has = |x: &str| w.iter().any(|y| y == x);
    let interface = |name: &str| access.interfaces.iter().any(|i| same_interface(i, name));
    let user_is = |name: &str| {
        access
            .user
            .as_deref()
            .is_some_and(|u| u.eq_ignore_ascii_case(name))
    };
    let ip = access
        .ip
        .as_deref()
        .is_some_and(|ip| mentions_ip(&line, ip));
    let starts = |p: &str| line == p || line.starts_with(&format!("{p} "));

    if vendor == Vendor::MikrotikRouterOs {
        let disables = has("disable") || has("disabled=yes") || has("disabled=true");
        let removes = has("remove") || disables;
        if starts("/interface") {
            let targets = named_interfaces(&w[1..]);
            if removes {
                e.down = targets;
            } else if has("enable") || has("disabled=no") {
                e.up = targets;
            }
        } else if starts("/ip address") && (removes || has("set")) {
            let on_path = named_interfaces(&w).iter().any(|i| interface(i));
            if ip || on_path {
                e.access = Some("mexe no IP de gerência".into());
            }
        } else if starts("/ip route") && removes {
            if line.contains("0.0.0.0/0") {
                e.access = Some("remove a rota padrão".into());
            }
        } else if starts("/ip service") {
            let ours = access.service.as_deref().is_some_and(has);
            let cut = disables
                || w.iter()
                    .any(|x| x.starts_with("port=") || x.starts_with("address="));
            if ours && cut {
                e.access = Some("mexe no serviço por onde a sessão entrou".into());
            }
        } else if starts("/user") && !starts("/user group") {
            let changes = removes || w.iter().any(|x| x.starts_with("password="));
            let ours = w
                .iter()
                .any(|x| user_is(x.strip_prefix("name=").unwrap_or(x)));
            if changes && ours {
                e.access = Some("mexe no usuário desta sessão".into());
            }
        } else if starts("/ip firewall filter") && has("add") && has("chain=input") {
            let narrowed = w.iter().any(|x| {
                [
                    "src-address",
                    "in-interface",
                    "protocol=",
                    "dst-port=",
                    "connection-state=",
                    "src-mac-address=",
                ]
                .iter()
                .any(|p| x.starts_with(p))
            });
            if !narrowed && (has("action=drop") || has("action=reject")) {
                e.access = Some("cria regra de entrada que descarta tudo".into());
            }
        }
        return e;
    }

    // Linux and shells. A verb right after the object tells `ip address del`
    // apart from the `ip address 10.0.0.1 24` of a router.
    if w[0] == "ip" {
        w.retain(|x| !x.starts_with('-'));
    }
    let has = |x: &str| w.iter().any(|y| y == x);
    const VERBS: &[&str] = &["add", "del", "delete", "set", "flush", "replace", "change"];
    if w[0] == "ip" && w.get(2).is_some_and(|v| VERBS.contains(&v.as_str())) {
        let dev = w
            .iter()
            .position(|x| x == "dev")
            .and_then(|at| w.get(at + 1))
            .cloned();
        match w[1].as_str() {
            "link" if has("down") || has("del") || has("delete") => {
                e.down = named_interfaces(&w[2..]);
            }
            "link" if has("up") => e.up = named_interfaces(&w[2..]),
            "addr" | "address" | "a" if has("del") || has("flush") => {
                if ip || dev.as_deref().is_some_and(interface) {
                    e.access = Some("remove o IP de gerência".into());
                }
            }
            "route" | "r" if has("del") && has("default") => {
                e.access = Some("remove a rota padrão".into());
            }
            _ => {}
        }
        return e;
    }
    match w[0].as_str() {
        "ifdown" => e.down = named_interfaces(&w[1..]),
        "ifconfig" if has("down") => e.down = named_interfaces(&w[1..]),
        "systemctl" | "service" if has("stop") || has("disable") || has("mask") => {
            if access.service.as_deref() == Some("ssh") && w.iter().any(|x| x.starts_with("ssh")) {
                e.access = Some("para o SSH desta sessão".into());
            }
        }
        "userdel" | "passwd" if w.last().is_some_and(|u| user_is(u)) => {
            e.access = Some("mexe no usuário desta sessão".into());
        }
        "iptables" => {
            let policy = line.contains("-p input drop");
            let drop_all = (line.contains("-a input") || line.contains("-i input"))
                && line.contains("-j drop")
                && !["-s", "-i ", "--dport", "-m"]
                    .iter()
                    .any(|f| line.replace("-i input", "").contains(f))
                && !line.contains("-p ");
            if policy || drop_all {
                e.access = Some("cria regra de entrada que descarta tudo".into());
            }
        }
        _ => {}
    }

    // IOS, VRP, OLT and the like.
    let negated = matches!(w[0].as_str(), "no" | "undo");
    let rest = if negated { &w[1..] } else { &w[..] };
    match rest.first().map(String::as_str) {
        Some("shutdown" | "shut") if rest.len() == 1 => {
            if let Some(i) = block {
                if negated {
                    e.up = vec![i.to_string()];
                } else {
                    e.down = vec![i.to_string()];
                }
            }
        }
        Some("interface") if negated => {
            e.down = block_interface(rest).into_iter().collect();
        }
        Some("vlan") if negated => {
            if let Some(id) = rest.get(1) {
                if interface(&format!("vlan{id}")) || interface(&format!("vlanif{id}")) {
                    e.access = Some("remove a VLAN de gerência".into());
                }
            }
        }
        Some("ip") if rest.get(1).is_some_and(|x| x == "address") => {
            if block.is_some_and(interface) {
                e.access = Some("mexe no IP de gerência".into());
            } else if negated && ip {
                e.access = Some("remove o IP de gerência".into());
            }
        }
        Some("ip") if negated && line.contains("0.0.0.0") && line.contains("route") => {
            e.access = Some("remove a rota padrão".into());
        }
        Some("username" | "local-user")
            if rest.get(1).is_some_and(|u| user_is(u))
                && (negated || has("password") || has("secret")) =>
        {
            e.access = Some("mexe no usuário desta sessão".into());
        }
        _ => {}
    }
    let service_off = match access.service.as_deref() {
        Some("ssh") => {
            negated && (line.contains("ssh") || line.contains("stelnet server enable"))
                || line.starts_with("stelnet server disable")
        }
        Some("telnet") => {
            negated && line.contains("telnet server") || line.starts_with("telnet server disable")
        }
        _ => false,
    };
    if service_off {
        e.access = Some("desliga o serviço por onde a sessão entrou".into());
    }
    e
}

/// Commands of one call, one per CLI line.
fn lines(cmds: &[String]) -> impl Iterator<Item = &str> {
    cmds.iter()
        .flat_map(|c| c.split(['\n', '\r', ';']))
        .flat_map(|c| c.split("&&"))
        .map(str::trim)
        .filter(|c| !c.is_empty())
}

/// Moves the configuration block along with `cmd`.
fn follow_block(block: &mut Option<String>, cmd: &str) {
    let w = words(cmd);
    if let Some(i) = block_interface(&w) {
        *block = Some(i);
    } else if matches!(
        w.first().map(String::as_str),
        Some("exit" | "quit" | "end" | "return" | "top")
    ) {
        *block = None;
    }
}

/// Why `cmds` need the person, if they do.
pub(crate) fn assess(
    vendor: Vendor,
    cmds: &[String],
    access: &Access,
    mut block: Option<String>,
    device: Option<&str>,
    groups: &[RedundancyGroup],
    already_down: &HashSet<(String, String)>,
) -> Option<String> {
    let mut down = already_down.clone();
    for cmd in lines(cmds) {
        if classify_network_command(vendor, cmd) == NetCmdRisk::ReadOnly {
            follow_block(&mut block, cmd);
            continue;
        }
        let e = effect(vendor, cmd, block.as_deref(), access);
        follow_block(&mut block, cmd);
        if let Some(why) = e.access {
            return Some(format!("pode derrubar a gerência: `{cmd}` {why}"));
        }
        if let Some(i) = e
            .down
            .iter()
            .find(|i| access.interfaces.iter().any(|a| same_interface(a, i)))
        {
            return Some(format!(
                "pode derrubar a gerência: `{cmd}` mexe em {i}, por onde esta sessão entrou"
            ));
        }
        let Some(device) = device else { continue };
        for i in &e.up {
            down.retain(|(d, x)| !(d.eq_ignore_ascii_case(device) && same_interface(x, i)));
        }
        if e.down.is_empty() {
            continue;
        }
        down.extend(
            e.down
                .iter()
                .map(|i| (device.to_ascii_lowercase(), i.clone())),
        );
        for g in groups {
            let members: Vec<(String, String)> = g
                .members
                .iter()
                .filter_map(|m| m.split_once(':'))
                .map(|(d, i)| (d.trim().to_ascii_lowercase(), i.trim().to_ascii_lowercase()))
                .collect();
            let hit = |d: &str, i: &str| {
                members
                    .iter()
                    .filter(|(md, mi)| md == d && same_interface(mi, i))
                    .count()
                    > 0
            };
            // This command turns a member down and, with what is already
            // down, a second one goes with it.
            let touches = e.down.iter().any(|i| hit(&device.to_ascii_lowercase(), i));
            let gone = members
                .iter()
                .filter(|(md, mi)| down.iter().any(|(d, i)| d == md && same_interface(mi, i)))
                .count();
            if touches && gone >= 2 {
                return Some(format!(
                    "derruba os dois lados da redundância `{}`: `{cmd}`",
                    g.name
                ));
            }
        }
    }
    None
}

fn commands_of(tool: &str, args: &Value) -> Vec<String> {
    let strings = |key: &str| -> Vec<String> {
        args[key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().or_else(|| v["cmd"].as_str()))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    match tool {
        "terminal_send" => args["input"]
            .as_str()
            .map(str::to_string)
            .into_iter()
            .collect(),
        "terminal_batch" => strings("commands"),
        "net_broadcast" => args["command"]
            .as_str()
            .map(str::to_string)
            .into_iter()
            .chain(strings("commands"))
            .collect(),
        "net_change" if args["dry_run"].as_bool() != Some(true) => strings("config_commands"),
        _ => Vec::new(),
    }
}

/// Reason to ask before running a terminal call, from what is known of its
/// session, the inventory and what was already turned down.
pub fn check(tool: &str, args: &Value, workspace: &Path) -> Option<String> {
    let cmds = commands_of(tool, args);
    if cmds.is_empty() {
        return None;
    }
    crate::terminal::list_active_terminals()
        .into_iter()
        .filter(|t| targets(tool, args, t))
        .find_map(|t| check_session(&t, &cmds, workspace))
}

/// Whether the call types into `t`: by id, or the `net_broadcast` filters.
fn targets(tool: &str, args: &Value, t: &TerminalSnapshot) -> bool {
    if let Some(id) = args["id"].as_str() {
        return t.id == id;
    }
    if tool != "net_broadcast" {
        return false;
    }
    if let Some(ids) = args["ids"].as_array().filter(|a| !a.is_empty()) {
        return ids.iter().any(|v| v.as_str() == Some(&t.id));
    }
    let matches = |key: &str, value: &Option<String>| {
        args[key].as_str().is_none_or(|f| {
            value
                .as_deref()
                .is_some_and(|v| v.to_ascii_lowercase().contains(&f.to_ascii_lowercase()))
        })
    };
    matches("client", &t.client) && matches("vendor", &t.vendor)
}

fn check_session(session: &TerminalSnapshot, cmds: &[String], workspace: &Path) -> Option<String> {
    let id = session.id.as_str();
    // Only device sessions: a local shell has no way in to lose.
    let vendor = session.vendor.as_deref().and_then(Vendor::parse)?;
    let root = zerith_core::Paths::resolve().root().to_path_buf();
    let user = session.device.as_deref().and_then(|name| {
        super::load_inventory(workspace, Some(&root))
            .ok()?
            .into_iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))
            .map(|d| d.user)
            .filter(|u| !u.is_empty())
    });
    let groups = super::load_redundancy(workspace, Some(&root));
    let (interfaces, block, down) = {
        let s = state();
        let known = s.sessions.get(id);
        (
            known
                .map(|k| k.access_interfaces.clone())
                .unwrap_or_default(),
            known.and_then(|k| k.block.clone()),
            s.down.clone(),
        )
    };
    let access = Access {
        ip: session.host.clone().filter(|h| !h.is_empty()),
        interfaces,
        user,
        service: session.transport.as_deref().map(str::to_ascii_lowercase),
    };
    assess(
        vendor,
        cmds,
        &access,
        block,
        session.device.as_deref(),
        &groups,
        &down,
    )
}

/// The interface names in `output` that hold `ip`: on the same line, or in the
/// `interface X` block above it.
pub(crate) fn access_interfaces(output: &str, ip: &str) -> Vec<String> {
    let mut block = None;
    let mut found = Vec::new();
    for line in output.lines() {
        let w = words(line);
        if let Some(i) = block_interface(&w) {
            block = Some(i);
        }
        let elsewhere = |x: &String| {
            matches!(x.as_str(), "route" | "via" | "from")
                || [
                    "in-interface",
                    "out-interface",
                    "src-address",
                    "dst-address",
                ]
                .iter()
                .any(|p| x.starts_with(p))
        };
        if !mentions_ip(line, ip) || w.iter().any(elsewhere) {
            continue;
        }
        let here: Vec<String> = w
            .iter()
            .map(|x| x.strip_prefix("interface=").unwrap_or(x))
            .map(|x| x.trim_end_matches(':').to_string())
            .filter(|x| looks_like_interface(x))
            .collect();
        match here.is_empty() {
            false => found.extend(here),
            true if w.iter().any(|x| x == "address") => found.extend(block.clone()),
            true => {}
        }
    }
    found
}

/// Records what a command that ran says about the session: where its address
/// lives, the block it is in and what it turned down.
pub(crate) fn observe(
    id: &str,
    vendor: Option<&str>,
    host: Option<&str>,
    device: Option<&str>,
    cmd: Option<&str>,
    output: &str,
) {
    let Some(vendor) = vendor.and_then(Vendor::parse) else {
        return;
    };
    let found = host
        .filter(|h| !h.is_empty())
        .map(|h| access_interfaces(output, h))
        .unwrap_or_default();
    let mut s = state();
    let session = s.sessions.entry(id.to_string()).or_default();
    for i in found {
        if !session.access_interfaces.contains(&i) {
            session.access_interfaces.push(i);
        }
    }
    let Some(cmd) = cmd else { return };
    let (mut block, mut changes) = (session.block.clone(), Vec::new());
    for line in lines(std::slice::from_ref(&cmd.to_string())) {
        let e = effect(vendor, line, block.as_deref(), &Access::default());
        follow_block(&mut block, line);
        changes.push((e.down, e.up));
    }
    session.block = block;
    let Some(device) = device.map(str::to_ascii_lowercase) else {
        return;
    };
    // A refused command turned nothing down.
    if super::has_cli_error(output).is_some() {
        return;
    }
    for (down, up) in changes {
        s.down.extend(down.into_iter().map(|i| (device.clone(), i)));
        for i in up {
            s.down
                .retain(|(d, x)| !(*d == device && same_interface(x, &i)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access() -> Access {
        Access {
            ip: Some("10.0.0.1".into()),
            interfaces: vec![
                "ether1".into(),
                "gigabitethernet0/0".into(),
                "vlanif100".into(),
            ],
            user: Some("noc".into()),
            service: Some("ssh".into()),
        }
    }

    fn ask(vendor: Vendor, cmds: &[&str]) -> Option<String> {
        let cmds: Vec<String> = cmds.iter().map(|c| c.to_string()).collect();
        assess(vendor, &cmds, &access(), None, None, &[], &HashSet::new())
    }

    #[test]
    fn a_change_on_the_session_path_asks() {
        use Vendor::*;
        let cases: &[(Vendor, &[&str])] = &[
            (MikrotikRouterOs, &["/interface disable ether1"]),
            (
                MikrotikRouterOs,
                &["/interface/ethernet/disable [find name=ether1]"],
            ),
            (
                MikrotikRouterOs,
                &["/ip address remove [find address=10.0.0.1/24]"],
            ),
            (MikrotikRouterOs, &["/ip service disable ssh"]),
            (MikrotikRouterOs, &["/ip service set ssh port=2222"]),
            (MikrotikRouterOs, &["/user set noc password=x"]),
            (
                MikrotikRouterOs,
                &["/ip route remove [find dst-address=0.0.0.0/0]"],
            ),
            (
                MikrotikRouterOs,
                &["/ip firewall filter add chain=input action=drop"],
            ),
            (
                CiscoIos,
                &["configure terminal", "interface Gi0/0", "shutdown"],
            ),
            (
                CiscoIos,
                &["interface GigabitEthernet 0/0", "no ip address"],
            ),
            (CiscoIos, &["no ip ssh"]),
            (CiscoIos, &["no username noc"]),
            (HuaweiVrp, &["undo vlan 100"]),
            (
                HuaweiVrp,
                &["interface Vlanif100", "ip address 10.9.9.9 24"],
            ),
            (Linux, &["sudo ip link set dev ether1 down"]),
            (Linux, &["ip addr del 10.0.0.1/24 dev ether1"]),
            (Linux, &["ip route del default"]),
            (Linux, &["systemctl stop sshd"]),
            (Linux, &["iptables -P INPUT DROP"]),
        ];
        for (vendor, cmds) in cases {
            assert!(ask(*vendor, cmds).is_some(), "{cmds:?} must ask");
        }
    }

    /// The other half: ordinary work must not start asking.
    #[test]
    fn work_off_the_session_path_is_not_stopped() {
        use Vendor::*;
        let cases: &[(Vendor, &[&str])] = &[
            (MikrotikRouterOs, &["/interface disable ether5"]),
            (MikrotikRouterOs, &["/interface disable ether10"]),
            (MikrotikRouterOs, &["/interface enable ether1"]),
            (MikrotikRouterOs, &["/interface set ether1 comment=uplink"]),
            (
                MikrotikRouterOs,
                &["/ip address add address=10.5.0.1/24 interface=ether1"],
            ),
            (
                MikrotikRouterOs,
                &["/ip address remove [find address=10.0.0.10/24]"],
            ),
            (MikrotikRouterOs, &["/ip address print"]),
            (MikrotikRouterOs, &["/ip service disable telnet"]),
            (MikrotikRouterOs, &["/user set outro password=x"]),
            (
                MikrotikRouterOs,
                &["/ip route remove [find dst-address=10.8.0.0/24]"],
            ),
            (
                MikrotikRouterOs,
                &["/ip firewall filter add chain=input action=drop protocol=tcp dst-port=23"],
            ),
            (
                MikrotikRouterOs,
                &["/ip firewall filter add chain=forward action=drop"],
            ),
            (CiscoIos, &["interface Gi0/1", "shutdown", "no shutdown"]),
            (CiscoIos, &["interface Gi0/0", "description uplink"]),
            (CiscoIos, &["interface Gi0/0", "no shutdown"]),
            (
                CiscoIos,
                &["interface Gi0/0", "exit", "interface Gi0/2", "shutdown"],
            ),
            (CiscoIos, &["show ip interface brief"]),
            (CiscoIos, &["no username outro"]),
            (
                HuaweiOlt,
                &["interface gpon 0/1", "ont add 0 sn-auth ABCD1234"],
            ),
            (HuaweiVrp, &["undo vlan 200"]),
            (Linux, &["ip link set ether5 down"]),
            (Linux, &["ip route add 10.8.0.0/24 via 10.0.0.254"]),
            (Linux, &["systemctl restart sshd"]),
            (Linux, &["systemctl stop nginx"]),
            (Linux, &["iptables -A INPUT -p tcp --dport 80 -j DROP"]),
            (Linux, &["iptables -I INPUT -s 1.2.3.4 -j DROP"]),
        ];
        for (vendor, cmds) in cases {
            assert_eq!(ask(*vendor, cmds), None, "{cmds:?} must run");
        }
    }

    #[test]
    fn the_access_interface_is_read_from_ordinary_listings() {
        let ip = "10.0.0.1";
        for (out, want) in [
            (
                "GigabitEthernet0/0   10.0.0.1   YES NVRAM  up  up",
                "gigabitethernet0/0",
            ),
            (" 0   10.0.0.1/24    10.0.0.0    ether1", "ether1"),
            (
                "eth0             UP             10.0.0.1/24 fe80::1/64",
                "eth0",
            ),
            (
                "Vlanif100                 10.0.0.1/24      up   up",
                "vlanif100",
            ),
            (
                "interface Vlan100\n ip address 10.0.0.1 255.255.255.0",
                "vlan100",
            ),
            (
                "add address=10.0.0.1/24 interface=ether3 network=10.0.0.0",
                "ether3",
            ),
        ] {
            assert_eq!(access_interfaces(out, ip), vec![want], "{out}");
        }
        assert!(access_interfaces("ether2  10.0.0.10/24", ip).is_empty());
        assert!(access_interfaces("dst-address=10.0.0.1 in-interface=ether5", ip).is_empty());
        assert!(access_interfaces("default via 10.0.0.1 dev eth0", ip).is_empty());
    }

    #[test]
    fn taking_the_second_side_of_a_redundancy_down_asks() {
        let groups = vec![RedundancyGroup {
            client: None,
            name: "balance".into(),
            members: vec!["borda:sfp1".into(), "borda:sfp2".into()],
        }];
        let run = |cmds: &[&str], down: &HashSet<(String, String)>| {
            let cmds: Vec<String> = cmds.iter().map(|c| c.to_string()).collect();
            assess(
                Vendor::MikrotikRouterOs,
                &cmds,
                &Access::default(),
                None,
                Some("borda"),
                &groups,
                down,
            )
        };
        let none = HashSet::new();
        assert_eq!(run(&["/interface disable sfp1"], &none), None);
        assert!(run(&["/interface disable sfp1,sfp2"], &none).is_some());
        assert!(run(
            &["/interface disable sfp1", "/interface disable sfp2"],
            &none
        )
        .is_some());
        let one_down: HashSet<_> = [("borda".to_string(), "sfp1".to_string())].into();
        assert!(run(&["/interface disable sfp2"], &one_down).is_some());
        // Unrelated work while a side is down goes through.
        assert_eq!(run(&["/interface disable sfp5"], &one_down), None);
        assert_eq!(
            run(
                &["/interface enable sfp1", "/interface disable sfp2"],
                &one_down
            ),
            None
        );
    }
}
