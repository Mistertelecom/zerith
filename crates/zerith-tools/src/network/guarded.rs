//! What a change typed in the terminal took down with it.
//!
//! `net_change` compares the device before and after; a change typed with
//! `terminal_batch` did not, and an interface or a neighbor lost with it was
//! only found later. The batch now reads the same shows around the change
//! and reports what fell. It undoes nothing and asks nothing.

use super::config_mode::in_config;
use super::*;
use crate::snapshot::Table;

/// Reading stops here on a slow device: the check never holds a change back.
const BUDGET: Duration = Duration::from_secs(4);

pub(super) struct Guard {
    vendor: Vendor,
    before: Vec<(String, Table)>,
}

/// The show as typed and the default command its template is indexed by.
/// Subscriber sessions come and go by themselves, and there are thousands.
fn typed(vendor: Vendor, cmd: &str) -> String {
    match vendor {
        Vendor::CiscoIos | Vendor::CiscoIosXe if cmd == "show ip interface brief" => {
            format!("{cmd} | exclude Virtual-Access")
        }
        Vendor::MikrotikRouterOs if cmd.starts_with("/interface print") => {
            format!("{cmd} where !dynamic")
        }
        _ => cmd.to_string(),
    }
}

fn read(id: &str, vendor: Vendor, cmds: &[&str], exec: &Exec<'_>) -> Option<Vec<(String, Table)>> {
    let started = std::time::Instant::now();
    let mut out = Vec::new();
    for cmd in cmds {
        let sent = typed(vendor, cmd);
        if started.elapsed() > BUDGET || refused_before(id, &sent).is_some() {
            continue;
        }
        let (rows, err) =
            run_change_commands(id, vendor, std::slice::from_ref(&sent), 5, false, exec).ok()?;
        if err.is_some() {
            return None;
        }
        for (_, text) in rows {
            match has_cli_error(&text) {
                Some(why) => remember_refused(id, &sent, why),
                None => out.push((cmd.to_string(), text)),
            }
        }
    }
    let mut tables = crate::snapshot::take(vendor.as_str(), &out);
    tables.retain(|(_, t)| t.is_ok());
    Some(tables)
}

/// A save, or a mode change alone, takes nothing down.
fn changes(vendor: Vendor, cmd: &str) -> bool {
    let first = cmd.split_whitespace().next().unwrap_or("");
    !matches!(
        first,
        "write" | "wr" | "copy" | "save" | "commit" | "end" | "exit" | "quit" | "return" | "enable"
    ) && !cmd.starts_with("configure")
        && !cmd.starts_with("conf ")
        && cmd != "system-view"
        && classify_network_command(vendor, cmd) != NetCmdRisk::ReadOnly
}

/// The state before a batch that changes the device; `None` when there is
/// nothing to compare: only reads, a vendor with no default shows, or a
/// session already inside the configuration.
pub(super) fn before(id: &str, vendor: Vendor, cmds: &[&String], exec: &Exec<'_>) -> Option<Guard> {
    let shows = crate::snapshot::default_commands(vendor.as_str());
    if shows.is_empty()
        || !cmds.iter().any(|c| changes(vendor, c))
        || in_config(vendor, &terminal::last_line(id))
    {
        return None;
    }
    let before = read(id, vendor, shows, exec).filter(|t| !t.is_empty())?;
    Some(Guard { vendor, before })
}

impl Guard {
    /// What is down now and was not, leaving out what `cmds` asked for.
    pub(super) fn after(&self, id: &str, cmds: &[&String], exec: &Exec<'_>) -> Option<String> {
        if !terminal::is_open(id) || in_config(self.vendor, &terminal::last_line(id)) {
            return None;
        }
        let shows: Vec<&str> = self.before.iter().map(|(c, _)| c.as_str()).collect();
        let after = read(id, self.vendor, &shows, exec)?;
        let asked = taken_down(cmds);
        let (mut fell, mut seen) = (Vec::new(), Vec::new());
        for (cmd, was) in &self.before {
            let (Ok((cols, was)), Some((_, Ok((_, now))))) =
                (was, after.iter().find(|(c, _)| c == cmd))
            else {
                continue;
            };
            seen.push(format!("`{cmd}`"));
            fell.extend(
                crate::snapshot::diff_table(cols, was, now)
                    .into_iter()
                    .filter(|line| went_down(line) && !was_asked(line, &asked)),
            );
        }
        if seen.is_empty() {
            return None;
        }
        Some(if fell.is_empty() {
            format!(
                "[conferência automática: nada mais caiu logo após a mudança ({})]",
                seen.join(", ")
            )
        } else {
            let more = fell.len().saturating_sub(20);
            fell.truncate(20);
            format!(
                "[conferência automática: CAIU logo após a mudança e não foi pedido:\n{}{}\n\
                 O Zerith não desfez nada: confirme se é efeito desta mudança e, se for, desfaça-a]",
                fell.join("\n"),
                if more > 0 {
                    format!("\n… e mais {more}")
                } else {
                    String::new()
                }
            )
        })
    }
}

/// The commands of the batch that take something down, each with the line it
/// was typed under (`interface Gi0/1`, `router bgp`).
fn taken_down(cmds: &[&String]) -> String {
    let mut under = String::new();
    let mut out = String::new();
    for line in cmds.iter().flat_map(|c| c.lines()) {
        let low = line.trim().to_ascii_lowercase();
        let first = low.split_whitespace().next().unwrap_or("");
        let down = low == "shutdown"
            || matches!(first, "no" | "undo" | "delete" | "clear" | "reset")
                && !low.contains(" shutdown")
            || low.starts_with("neighbor ") && low.ends_with(" shutdown")
            || [
                " disable",
                "disabled=yes",
                " remove",
                " reset",
                "/disable",
                "/remove",
            ]
            .iter()
            .any(|w| low.contains(w));
        if down {
            out.push_str(&format!("{under} {low}\n"));
        }
        if matches!(first, "interface" | "int") {
            under = low;
        } else if matches!(first, "exit" | "quit" | "end" | "return") {
            under.clear();
        }
    }
    out
}

/// A line of [`crate::snapshot::diff_table`] that lost a good state.
fn went_down(line: &str) -> bool {
    if line.starts_with("- gone") {
        return true;
    }
    let good = |v: &str| {
        let v = v.trim().to_ascii_lowercase();
        v.starts_with("up")
            || v.starts_with("full")
            || matches!(
                v.as_str(),
                "established" | "connected" | "online" | "working" | "running" | "normal" | "r"
            )
            // Cisco shows the prefix count where the state would be.
            || (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
    };
    let Some((_, fields)) = line.split_once(": ").filter(|_| line.starts_with("~ ")) else {
        return false;
    };
    fields.split(", ").any(|f| {
        let Some((col, change)) = f.split_once(": ") else {
            return false;
        };
        let state = ["status", "state", "proto", "phy", "link"]
            .iter()
            .any(|c| col.contains(c));
        state
            && change
                .split_once(" -> ")
                .is_some_and(|(x, y)| good(x) && !good(y))
    })
}

/// The row `line` is about is named in the commands that take things down.
fn was_asked(line: &str, asked: &str) -> bool {
    let key = line.split(": ").next().unwrap_or("");
    let key = if line.starts_with("- gone") {
        line.trim_start_matches("- gone: ")
    } else {
        key.trim_start_matches("~ ")
    };
    // `interface range Gi0/1 - 4` names more than it spells.
    if asked.contains(" range ") && key.contains("interface=") {
        return true;
    }
    key.split_whitespace()
        .filter_map(|kv| kv.split_once('='))
        .any(|(_, v)| !v.is_empty() && names(asked, &v.to_ascii_lowercase()))
}

/// `name` in `text` as a whole word, `gi0/1` standing for
/// `gigabitethernet0/1`.
fn names(text: &str, name: &str) -> bool {
    let split = |s: &str| {
        let at = s.find(|c: char| c.is_ascii_digit()).unwrap_or(s.len());
        (s[..at].to_string(), s[at..].to_string())
    };
    let (kind, number) = split(name);
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || "\"'[]=,;".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().enumerate().any(|(i, w)| {
        if *w == name {
            return true;
        }
        let (k, mut n) = split(w);
        // `interface GigabitEthernet 0/1`
        if n.is_empty() {
            n = words.get(i + 1).unwrap_or(&"").to_string();
        }
        !number.is_empty() && n == number && k.len() >= 2 && kind.starts_with(&k)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_fell_without_being_asked_is_told() {
        let asked = |cmds: &[&str]| {
            let owned: Vec<String> = cmds.iter().map(|s| s.to_string()).collect();
            taken_down(&owned.iter().collect::<Vec<_>>())
        };
        let gi1 = "~ interface=GigabitEthernet0/1: status: up -> administratively down, proto: up -> down";
        assert!(went_down(gi1));
        for cmds in [
            ["interface Gi0/1", "shutdown"],
            ["interface GigabitEthernet 0/1", "shutdown"],
            ["interface range Gi0/1 - 4", "shutdown"],
        ] {
            assert!(was_asked(gi1, &asked(&cmds)), "{cmds:?}");
        }
        for cmds in [
            ["interface Gi0/11", "shutdown"],
            ["interface Gi0/2", "shutdown"],
            // Named, but nothing asked it to go down.
            ["interface Gi0/1", "ip mtu 1400"],
            ["interface Gi0/1", "no shutdown"],
        ] {
            assert!(!was_asked(gi1, &asked(&cmds)), "{cmds:?}");
        }
        let peer =
            "~ bgp_neighbor=192.0.2.1 address_family=IPv4: state_or_prefixes_received: 120 -> Idle";
        assert!(went_down(peer));
        assert!(was_asked(
            peer,
            &asked(&["router bgp 1", "neighbor 192.0.2.1 shutdown"])
        ));
        assert!(!was_asked(
            peer,
            &asked(&["router bgp 1", "neighbor 192.0.2.1 route-map X in"])
        ));
        assert!(!was_asked(
            peer,
            &asked(&["router bgp 1", "no neighbor 192.0.2.10"])
        ));
        let ether = "~ name=ether2: status: R -> X";
        assert!(went_down(ether));
        assert!(was_asked(ether, &asked(&["/interface disable ether2"])));
        assert!(!was_asked(ether, &asked(&["/interface disable ether20"])));
        for up in [
            "~ interface=Gi0/1: status: down -> up",
            "~ interface=Gi0/1: ip_address: 10.0.0.1 -> 10.0.0.2",
            "~ neighbor_id=1: state: FULL/DR -> FULL/BDR",
            "+ new: interface=Lo9",
        ] {
            assert!(!went_down(up), "{up}");
        }
    }

    #[test]
    fn a_batch_reports_the_port_that_fell_with_the_change() {
        super::super::tests::with_fake_router("R1#", "cisco_ios", |id, ctx, exec| {
            let run = |cmds: Value| {
                let t = std::time::Instant::now();
                let out = terminal_batch(&json!({"id": id, "commands": cmds}), ctx, exec).unwrap();
                (out, t.elapsed().as_secs_f32())
            };
            // The fictitious router takes Gi0/1 down on any `shutdown`.
            let (out, first) = run(json!(["interface Gi0/0", "shutdown"]));
            assert!(out.contains("CAIU logo após"), "{out}");
            assert!(out.contains("GigabitEthernet0/1"), "{out}");
            run(json!(["no shutdown"]));
            // The first one also compiled the templates, once per process.
            let (out, with) = run(json!(["interface Gi0/1", "shutdown"]));
            assert!(out.contains("nada mais caiu"), "{out}");
            // A read costs nothing more, and neither does a save.
            for cmds in [
                json!(["show clock", "show version"]),
                json!(["write memory"]),
            ] {
                let (out, _) = run(cmds);
                assert!(!out.contains("conferência automática"), "{out}");
            }
            let (_, plain) = run(json!(["show clock", "show version"]));
            println!("MEDIDA conferencia: primeira={first:.2}s mudanca={with:.2}s leitura_igual={plain:.2}s");
            assert!(with - plain < 2.0, "{with} {plain}");
        });
    }
}
