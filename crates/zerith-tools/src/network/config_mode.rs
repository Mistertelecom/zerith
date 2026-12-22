//! How each CLI enters and leaves its configuration mode, for `net_change`.
//!
//! The commands of a change used to go out at the exec prompt when no native
//! rollback was used: a Cisco refused the first one and the model's own
//! `exit` then closed the session. The prompt says which mode the session is
//! in, so leaving is a check, never a guess.

use super::*;

pub(super) struct ConfigMode {
    enter: &'static str,
    /// Candidate configurations only: nothing is live before it.
    commit: Option<&'static str>,
    /// One level up or straight out; [`leave`] repeats it until the prompt
    /// is out of the configuration.
    leave: &'static str,
    /// Drops an uncommitted candidate.
    abandon: &'static [&'static str],
}

/// `None`: changes are typed at the prompt itself (RouterOS, Linux,
/// FortiOS), or the way in is not confirmed (FiberHome, V-SOL): the commands
/// go as they were given.
pub(super) fn config_mode(vendor: Vendor) -> Option<ConfigMode> {
    let (enter, commit, leave, abandon): (_, _, _, &'static [&'static str]) = match vendor {
        Vendor::CiscoIos
        | Vendor::CiscoIosXe
        | Vendor::CiscoNxos
        | Vendor::AristaEos
        | Vendor::ZteOlt
        | Vendor::ParksOlt => ("configure terminal", None, "end", &[]),
        Vendor::CiscoXr => ("configure", Some("commit"), "end", &["abort"]),
        Vendor::HuaweiVrp => ("system-view", None, "return", &[]),
        Vendor::HuaweiOlt => ("config", None, "quit", &[]),
        Vendor::Datacom | Vendor::DatacomDmos => ("config", Some("commit"), "exit", &["abort"]),
        Vendor::DatacomDmswitch => ("configure", None, "exit", &[]),
        Vendor::JuniperJunos => (
            "configure",
            Some("commit"),
            "exit configuration-mode",
            &["rollback 0"],
        ),
        Vendor::VyOS => ("configure", Some("commit"), "exit", &["discard"]),
        _ => return None,
    };
    Some(ConfigMode {
        enter,
        commit,
        leave,
        abandon,
    })
}

/// The prompt is inside the configuration: `R1(config-if)#`, `[HW-GE0/0/1]`,
/// `noc@mx#`.
pub(super) fn in_config(vendor: Vendor, prompt: &str) -> bool {
    let p = prompt.trim();
    match vendor {
        Vendor::HuaweiVrp => p.starts_with('[') && p.ends_with(']'),
        Vendor::JuniperJunos | Vendor::VyOS => p.ends_with('#'),
        _ => p.contains("(conf") && p.ends_with('#'),
    }
}

/// The caller opens the configuration itself.
fn enters(vendor: Vendor, cmd: &str) -> bool {
    let first = cmd
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(vendor, Vendor::HuaweiVrp) {
        return first.len() >= 3 && "system-view".starts_with(&first);
    }
    first.len() >= 4 && "configure".starts_with(&first)
        || (vendor == Vendor::JuniperJunos && first == "edit" && !cmd.trim().contains(' '))
}

/// The commands of a change (or of its undo) as they are typed, and where
/// the commit sits.
pub(super) struct Wrapped {
    pub commands: Vec<String>,
    pub commit_step: Option<usize>,
    pub abandon: Vec<String>,
}

pub(super) fn wrap(vendor: Vendor, commands: Vec<String>) -> Wrapped {
    let is_commit = |c: &String| c.split_whitespace().next() == Some("commit");
    let Some(mode) = config_mode(vendor).filter(|_| !commands.is_empty()) else {
        return Wrapped {
            commands,
            commit_step: None,
            abandon: Vec::new(),
        };
    };
    let mut all = commands;
    if !all.iter().any(|c| enters(vendor, c)) {
        all.insert(0, mode.enter.to_string());
        if let Some(commit) = mode.commit {
            if !all.iter().any(is_commit) {
                all.push(commit.to_string());
            }
        }
    }
    let commit_step = mode.commit.and_then(|_| all.iter().position(is_commit));
    Wrapped {
        commit_step,
        abandon: if commit_step.is_some() {
            mode.abandon.iter().map(|c| c.to_string()).collect()
        } else {
            Vec::new()
        },
        commands: all,
    }
}

/// How many of the first commands of `sequence` only open the configuration.
pub(super) fn entry_len(vendor: Vendor, sequence: &[String]) -> usize {
    sequence
        .iter()
        .position(|c| enters(vendor, c))
        .map_or(0, |i| i + 1)
}

/// Out of the configuration, whatever the depth. Reads the prompt before each
/// step, so a session already at exec is never sent an `exit` (that closes
/// it). `discard`: what a two-stage VRP still holds is dropped instead of
/// committed.
pub(super) fn leave(id: &str, vendor: Vendor, discard: bool, exec: &Exec<'_>) -> Result<()> {
    let Some(mode) = config_mode(vendor) else {
        return Ok(());
    };
    for _ in 0..6 {
        let prompt = terminal::last_line(id);
        if !terminal::is_open(id) || !in_config(vendor, &prompt) {
            return Ok(());
        }
        // `[*HW]`: a two-stage VRP with a candidate, that asks on the way out.
        if vendor == Vendor::HuaweiVrp && prompt.trim().starts_with("[*") {
            let settle = if discard {
                "clear configuration candidate"
            } else {
                "commit"
            };
            run_change_commands(id, vendor, &[settle.to_string()], 60, false, exec)?;
        }
        run_change_commands(id, vendor, &[mode.leave.to_string()], 20, false, exec)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::sim::with_server;
    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Ios {
        /// `archive` configured: `configure terminal revert timer` works.
        archive: bool,
        /// Whether `archive` / `path flash:...` is accepted.
        flash: bool,
        /// Neighbour that goes down with `shutdown` anywhere.
        running: Vec<String>,
        closed_by_exit: bool,
        timer: Option<Vec<String>>,
        log: Vec<String>,
    }

    /// An IOS that is strict about modes: configuration at exec and exec in
    /// configuration are `% Invalid input`, and `exit` at exec hangs up.
    fn fake_ios(archive: bool, flash: bool) -> (u16, Arc<Mutex<Ios>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(Ios {
            archive,
            flash,
            ..Ios::default()
        }));
        let st = state.clone();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = l.accept() else { return };
            let mut mode = 0u8; // 0 exec, 1 (config), 2 (config-if)
            let prompt = |m: u8| ["R1#", "R1(config)#", "R1(config-if)#"][m as usize];
            let _ = s.write_all(prompt(mode).as_bytes());
            let (mut line, mut b) = (Vec::new(), [0u8; 1]);
            while matches!(s.read(&mut b), Ok(1)) {
                match b[0] {
                    b'\n' => continue,
                    b'\r' => {}
                    k => {
                        line.push(k);
                        continue;
                    }
                }
                let cmd = String::from_utf8_lossy(&std::mem::take(&mut line)).into_owned();
                let mut st = st.lock().unwrap();
                if !cmd.is_empty() {
                    st.log.push(cmd.clone());
                }
                const BAD: &str = "% Invalid input detected at '^' marker.\r\n";
                let has = |st: &Ios, c: &str| st.running.iter().any(|r| r == c);
                let out = match (mode, cmd.as_str()) {
                    (_, "") => String::new(),
                    (0, "configure terminal") => {
                        mode = 1;
                        "Enter configuration commands, one per line.  End with CNTL/Z.\r\n".into()
                    }
                    (0, c) if c.starts_with("configure terminal revert timer") => {
                        if st.archive {
                            st.timer = Some(st.running.clone());
                            mode = 1;
                            "Rollback Confirmed Change: Backing up current running config\r\n"
                                .into()
                        } else {
                            "%Archive is not configured\r\n".into()
                        }
                    }
                    (0, "configure confirm") => match st.timer.take() {
                        Some(_) => String::new(),
                        None => "%No Rollback Confirmed Change pending\r\n".into(),
                    },
                    (0, "configure revert now") => match st.timer.take() {
                        Some(old) => {
                            st.running = old;
                            "Rollback Done\r\n".into()
                        }
                        None => "%No Rollback Confirmed Change pending\r\n".into(),
                    },
                    (0, "exit") => {
                        st.closed_by_exit = true;
                        return;
                    }
                    (0, "show ip bgp summary") => {
                        if has(&st, "shutdown") {
                            "192.0.2.1 4 64500 Idle\r\n".into()
                        } else {
                            "192.0.2.1 4 64500 Established\r\n".into()
                        }
                    }
                    (0, _) => BAD.into(),
                    (_, "end") => {
                        mode = 0;
                        String::new()
                    }
                    (m, "exit") => {
                        mode = m - 1;
                        String::new()
                    }
                    (_, c) if c.starts_with("show") || c.contains("wrong") => BAD.into(),
                    (_, "archive") => {
                        mode = 2;
                        String::new()
                    }
                    (_, c) if c.trim_start_matches("no ").starts_with("path ") => {
                        if st.flash {
                            st.archive = !c.starts_with("no ");
                            String::new()
                        } else {
                            BAD.into()
                        }
                    }
                    (_, c) => {
                        match c.strip_prefix("no ") {
                            Some(old) => st.running.retain(|r| r != old),
                            None => st.running.push(c.to_string()),
                        }
                        if ["interface ", "radius server ", "ip sla "]
                            .iter()
                            .any(|p| c.starts_with(p))
                        {
                            mode = 2;
                        }
                        String::new()
                    }
                };
                let _ = s.write_all(format!("{cmd}\r\n{out}{}", prompt(mode)).as_bytes());
            }
        });
        (port, state)
    }

    fn change(archive: bool, args: Value, check: impl FnOnce(&Value, &Ios)) {
        change_on(archive, false, args, check);
    }

    fn change_on(archive: bool, flash: bool, args: Value, check: impl FnOnce(&Value, &Ios)) {
        let (port, state) = fake_ios(archive, flash);
        with_server("cisco_iosxe", port, |id, ctx, exec| {
            let mut args = args;
            args["id"] = json!(id);
            let out = net_change(&args, ctx, exec).unwrap_or_else(|e| panic!("{e}\n{args}"));
            let v: Value = serde_json::from_str(&out).unwrap();
            let st = state.lock().unwrap();
            println!("MEDIDA net_change {}: {:?}", v["status"], st.log);
            assert!(!st.closed_by_exit, "the session was closed: {:?}", st.log);
            assert!(terminal::is_open(id));
            assert!(!in_config(Vendor::CiscoIosXe, &terminal::last_line(id)));
            check(&v, &st);
        });
    }

    /// The four changes that failed on real routers, with other names.
    #[test]
    fn the_changes_that_failed_on_cisco_apply_without_native_rollback() {
        for (cfg, undo) in [
            (
                json!([
                    "radius server NOC-1",
                    "address ipv4 192.0.2.10 auth-port 1812 acct-port 1813",
                    "exit"
                ]),
                json!(["no radius server NOC-1"]),
            ),
            (
                json!(["ip sla 77", "icmp-echo 192.0.2.20", "exit", "exit"]),
                json!(["no ip sla 77"]),
            ),
            (
                json!([
                    "configure terminal",
                    "interface Virtual-Template9",
                    "ip mtu 1480",
                    "end"
                ]),
                json!([
                    "configure terminal",
                    "interface Virtual-Template9",
                    "no ip mtu 1480",
                    "end"
                ]),
            ),
            (
                json!([
                    "ip nat inside source static tcp 192.0.2.30 80 198.51.100.7 8080 extendable"
                ]),
                json!([
                    "no ip nat inside source static tcp 192.0.2.30 80 198.51.100.7 8080 extendable"
                ]),
            ),
        ] {
            let first = cfg
                .as_array()
                .unwrap()
                .iter()
                .find(|c| *c != "configure terminal")
                .unwrap()
                .clone();
            change(
                false,
                json!({"config_commands": cfg, "rollback_commands": undo, "use_vendor_rollback": false}),
                |v, st| {
                    assert_eq!(v["status"], "committed", "{v}");
                    assert!(st.running.iter().any(|r| *r == first), "{:?}", st.running);
                },
            );
        }
    }

    #[test]
    fn a_failed_check_or_command_is_undone_from_any_mode() {
        let bgp = json!({
            "config_commands": ["router bgp 64500", "shutdown"],
            "rollback_commands": ["no shutdown", "no router bgp 64500"],
            "post_checks": ["show ip bgp summary"],
            "forbid_patterns": ["Idle"],
        });
        for native in [true, false] {
            let mut args = bgp.clone();
            args["use_vendor_rollback"] = json!(native);
            change(native, args, |v, st| {
                assert_eq!(v["status"], "rolled_back", "{v}");
                assert!(st.running.is_empty(), "{:?}", st.running);
            });
            // Stops two levels down, after one command went in.
            change(
                native,
                json!({
                    "config_commands": ["interface Gi0/1", "wrong thing"],
                    "rollback_commands": ["no interface Gi0/1"],
                    "use_vendor_rollback": native,
                }),
                |v, st| {
                    assert_eq!(v["status"], "rolled_back", "{v}");
                    assert!(st.running.is_empty(), "{:?}", st.running);
                },
            );
        }
    }

    /// Without `archive` the router gets a path for the change, so its own
    /// timer guards the access, and loses it at the end.
    #[test]
    fn a_router_without_archive_still_guards_the_change_by_itself() {
        let cfg = json!({
            "config_commands": ["interface Gi0/1", "description noc"],
            "forbid_patterns": [],
        });
        change_on(false, true, cfg.clone(), |v, st| {
            assert_eq!(v["status"], "committed", "{v}");
            assert_eq!(v["plan"]["rollback_mode"], "iosxe_revert_timer");
            assert!(
                v["note"].as_str().unwrap().contains("retirei no fim"),
                "{v}"
            );
            assert_eq!(st.running, ["interface Gi0/1", "description noc"]);
            assert!(st.timer.is_none() && !st.archive, "{:?}", st.log);
        });
        // A failed check: the router goes back and the path goes away too.
        let mut bad = cfg;
        bad["config_commands"] = json!(["interface Gi0/1", "shutdown"]);
        bad["post_checks"] = json!(["show ip bgp summary"]);
        bad["forbid_patterns"] = json!(["Idle"]);
        change_on(false, true, bad, |v, st| {
            assert_eq!(v["status"], "rolled_back", "{v}");
            assert!(st.running.is_empty() && !st.archive, "{:?}", st.log);
        });
        // The owner's `archive` is used as it is.
        change_on(
            true,
            true,
            json!({"config_commands": ["interface Gi0/1", "description x"]}),
            |v, st| {
                assert_eq!(v["status"], "committed", "{v}");
                assert!(
                    st.archive && !st.log.iter().any(|c| c.contains("path")),
                    "{:?}",
                    st.log
                );
            },
        );
    }

    #[test]
    fn a_refused_first_command_or_timer_says_nothing_changed() {
        for native in [true, false] {
            change(
                native,
                json!({
                    "config_commands": ["wrong thing", "description x"],
                    "rollback_commands": ["no description x"],
                    "use_vendor_rollback": native,
                }),
                |v, st| {
                    assert_eq!(v["status"], "not_applied", "{v}");
                    assert!(st.running.is_empty() && st.timer.is_none());
                },
            );
        }
        // No `archive`: the explicit rollback takes over, and it is said.
        let cfg = json!({
            "config_commands": ["interface Gi0/1", "description noc"],
            "rollback_commands": ["interface Gi0/1", "no description noc"],
        });
        change(false, cfg.clone(), |v, st| {
            assert_eq!(v["status"], "committed", "{v}");
            assert_eq!(v["plan"]["rollback_mode"], "explicit_rollback");
            assert!(v["note"].as_str().unwrap().contains("revert timer"), "{v}");
            assert_eq!(st.running, ["interface Gi0/1", "description noc"]);
        });
        let mut alone = cfg;
        alone.as_object_mut().unwrap().remove("rollback_commands");
        change(false, alone, |v, st| {
            assert_eq!(v["status"], "not_applied", "{v}");
            assert!(v["note"].as_str().unwrap().contains("rollback_commands"));
            assert!(st.running.is_empty());
        });
    }

    #[test]
    fn each_vendor_is_wrapped_in_its_own_mode() {
        let w = |v, c: &[&str]| wrap(v, c.iter().map(|s| s.to_string()).collect());
        assert_eq!(
            w(Vendor::HuaweiVrp, &["interface GE0/0/1"]).commands,
            ["system-view", "interface GE0/0/1"]
        );
        assert_eq!(
            w(Vendor::HuaweiOlt, &["vlan 100 smart"]).commands,
            ["config", "vlan 100 smart"]
        );
        for v in [Vendor::ZteOlt, Vendor::ParksOlt, Vendor::CiscoNxos] {
            assert_eq!(w(v, &["vlan 9"]).commands, ["configure terminal", "vlan 9"]);
        }
        for v in [Vendor::DatacomDmos, Vendor::JuniperJunos, Vendor::CiscoXr] {
            let got = w(v, &["x"]);
            assert_eq!(got.commands[2], "commit", "{v:?}");
            assert_eq!(got.commit_step, Some(2));
            assert!(!got.abandon.is_empty());
        }
        for v in [
            Vendor::MikrotikRouterOs,
            Vendor::Linux,
            Vendor::FiberHomeOlt,
        ] {
            assert_eq!(w(v, &["x"]).commands, ["x"]);
        }
        // Already opened by the caller, in any spelling.
        assert_eq!(
            w(Vendor::CiscoIos, &["conf t", "x"]).commands,
            ["conf t", "x"]
        );
        assert_eq!(w(Vendor::HuaweiVrp, &["sys", "x"]).commands, ["sys", "x"]);
        assert_eq!(w(Vendor::CiscoIos, &[]).commands.len(), 0);

        for (v, p, inside) in [
            (Vendor::CiscoIos, "R1(config-if)#", true),
            (Vendor::CiscoIos, "R1#", false),
            (Vendor::HuaweiVrp, "[*HW-GE0/0/1]", true),
            (Vendor::HuaweiVrp, "<HW>", false),
            (Vendor::HuaweiOlt, "MA5800-X7(config-if-gpon-0/1)#", true),
            (Vendor::JuniperJunos, "noc@mx#", true),
            (Vendor::JuniperJunos, "noc@mx>", false),
        ] {
            assert_eq!(in_config(v, p), inside, "{p}");
        }
    }
}
