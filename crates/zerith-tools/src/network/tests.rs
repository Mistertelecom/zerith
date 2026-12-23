use super::*;
#[allow(unused_imports)]
use super::{diff::*, path::*, probe::*};

/// Descrição diz o que faz, quando usar e o que devolve; propaganda só
/// gasta schema em toda requisição.
#[test]
fn network_descriptions_carry_no_marketing() {
    for t in all() {
        let s = t.spec();
        let text = format!("{} {} {}", s.description, s.returns, s.parameters).to_lowercase();
        for word in [
            "alta velocidade",
            "poderos",
            "100%",
            "automaticamente",
            "!\"",
        ] {
            assert!(!text.contains(word), "{}: {word}", s.name);
        }
        assert!(s.description.chars().count() < 600, "{}", s.name);
    }
}

#[test]
fn inventory_parses_and_merges_workspace_over_global() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(ws.join(".zerith")).unwrap();
    std::fs::write(
        root.join("inventory.toml"),
        r#"
[[devices]]
name = "core-01"
host = "10.0.0.1"
user = "admin"
vendor = "cisco_ios"
role = "core"
tags = ["global"]
"#,
    )
    .unwrap();
    std::fs::write(
        ws.join(".zerith/inventory.toml"),
        r#"
[[devices]]
name = "core-01"
host = "10.0.0.99"
user = "netops"
vendor = "huawei_vrp"
role = "border"
secret_ref = "netops_key"
jump_host = "bastion@192.0.2.5"
legacy_ssh = true
tags = ["bgp"]
"#,
    )
    .unwrap();

    let list = load_inventory(&ws, Some(&root)).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].host, "10.0.0.99");
    assert_eq!(list[0].vendor, Vendor::HuaweiVrp);
    assert_eq!(list[0].role, DeviceRole::Border);
    assert!(list[0].legacy_ssh);

    let ssh = build_ssh_command(&list[0]).unwrap();
    assert!(ssh.contains("-J bastion@192.0.2.5"), "{ssh}");
    assert!(ssh.contains("diffie-hellman-group14-sha1"), "{ssh}");
    assert!(ssh.contains("MACs=+hmac-sha1"), "{ssh}");
    assert!(ssh.contains("netops@10.0.0.99"), "{ssh}");
    // With a key file, only that key is offered.
    let mut keyed = list[0].clone();
    keyed.identity_file = Some("~/.ssh/id_ed25519".into());
    let ssh = build_ssh_command(&keyed).unwrap();
    assert!(ssh.contains("IdentitiesOnly=yes"), "{ssh}");
}

#[test]
fn ssh_builder_rejects_flag_and_shell_injection() {
    let mut dev = DeviceEntry {
        host: "-oProxyCommand=id".into(),
        user: "admin".into(),
        ..Default::default()
    };
    assert!(build_ssh_command(&dev).is_err());
    for bad in [
        "10.0.0.1;id",
        "host > /tmp/pwned",
        "host</etc/passwd",
        "host$(id)",
        "host`id`",
        "host(1)",
        "host'x",
        "host\"x",
        "host\\x",
        "host*",
    ] {
        dev.host = bad.into();
        assert!(build_ssh_command(&dev).is_err(), "{bad}");
    }
}

#[test]
fn linux_reads_that_change_state_are_not_read_only() {
    for c in [
        "ip route del default",
        "ip route flush table main",
        "ip route replace default via 10.0.0.1",
        "ip addr flush dev eth0",
        "ip addr del 10.0.0.2/24 dev eth0",
        "ip neigh flush all",
        "ss -K dst 10.0.0.1",
        "cat $(systemctl stop networking)",
        "uptime `reboot`",
    ] {
        assert_eq!(
            classify_network_command(Vendor::Linux, c),
            NetCmdRisk::Mutation,
            "{c}"
        );
    }
    for (v, c) in [
        (Vendor::Linux, "ip route"),
        (Vendor::Linux, "ip -br addr"),
        (Vendor::Linux, "ss -tunap"),
        (Vendor::Linux, "systemctl status bird"),
        (Vendor::Linux, "uptime"),
        (Vendor::Proxmox, "qm list"),
        (Vendor::UbiquitiAirOs, "mca-status"),
    ] {
        assert_eq!(classify_network_command(v, c), NetCmdRisk::ReadOnly, "{c}");
    }
}

#[test]
fn vendor_syntax_cannot_hide_a_command_in_a_read() {
    for (v, c) in [
        (
            Vendor::MikrotikRouterOs,
            "/user print where [/user/add name=x group=full password=y]",
        ),
        (
            Vendor::MikrotikRouterOs,
            "/interface print where [/interface/disable ether1]",
        ),
        (Vendor::CiscoNxos, "show run > bootflash:x.cfg"),
        (Vendor::VyOS, "sh -c 'sudo reboot'"),
    ] {
        assert_ne!(classify_network_command(v, c), NetCmdRisk::ReadOnly, "{c}");
    }
    for (v, c) in [
        (Vendor::MikrotikRouterOs, "/ip address print"),
        (Vendor::CiscoNxos, "show run"),
        (Vendor::CiscoIos, "sh ip int br"),
        (Vendor::VyOS, "show interfaces"),
    ] {
        assert_eq!(classify_network_command(v, c), NetCmdRisk::ReadOnly, "{c}");
    }
}

/// Three boxes on one address, each on its own port (behind a NAT or in
/// a lab): each open terminal matches only its own device.
#[test]
fn a_terminal_matches_only_its_own_device_on_a_shared_host() {
    let snap = |device: &str| terminal::TerminalSnapshot {
        id: format!("t-{device}"),
        command: String::new(),
        alive: true,
        busy: false,
        vendor: None,
        device: Some(format!("isp-lab/{device}")),
        host: Some("127.0.0.1".into()),
        role: None,
        client: Some("isp-lab".into()),
        vpn: None,
        transport: None,
        idle_secs: 0,
    };
    let dev = |name: &str| DeviceEntry {
        name: name.into(),
        client: Some("isp-lab".into()),
        host: "127.0.0.1".into(),
        ..DeviceEntry::default()
    };
    let open = [snap("borda-1"), snap("borda-2"), snap("agreg-1")];
    for want in ["borda-1", "borda-2", "agreg-1"] {
        let hits: Vec<_> = open
            .iter()
            .filter(|t| snapshot_matches_device(t, &dev(want)))
            .map(|t| t.id.clone())
            .collect();
        assert_eq!(hits, [format!("t-{want}")], "{want}");
    }
    // A terminal opened by hand (no device name) still matches by host.
    let mut bare = snap("x");
    bare.device = None;
    assert!(snapshot_matches_device(&bare, &dev("borda-2")));
}

#[test]
fn dangerous_commands_behind_wrappers_and_other_spellings() {
    for (v, c) in [
        (Vendor::CiscoIos, "do reload"),
        (Vendor::CiscoIos, "rel"),
        (Vendor::CiscoIos, "wr er"),
        (Vendor::CiscoIos, "configure replace flash:base.cfg force"),
        (Vendor::CiscoXr, "commit replace"),
        (Vendor::JuniperJunos, "run request system reboot"),
        (Vendor::JuniperJunos, "load override terminal"),
        (Vendor::MikrotikRouterOs, "/system/reboot"),
        (Vendor::MikrotikRouterOs, "system reboot"),
        (Vendor::MikrotikRouterOs, "/system/reset-configuration"),
        (Vendor::Linux, "sudo reboot"),
        (Vendor::Linux, "shutdown -r now"),
        (Vendor::Linux, "systemctl reboot"),
        (Vendor::Linux, "iptables -t nat -F"),
        (Vendor::HuaweiVrp, "undo bgp 65000"),
        (Vendor::HuaweiOlt, "ont delete 0 all"),
    ] {
        assert_eq!(
            classify_network_command(v, c),
            NetCmdRisk::Dangerous,
            "{v:?} {c}"
        );
    }
    // Not dangerous: words that only look alike.
    for (v, c) in [
        (Vendor::CiscoIos, "show reload"),
        (Vendor::CiscoIos, "write memory"),
        (Vendor::CiscoIos, "no shutdown"),
        (Vendor::Linux, "iptables -L -n"),
    ] {
        assert_ne!(classify_network_command(v, c), NetCmdRisk::Dangerous, "{c}");
    }
}

#[test]
fn network_command_classifier_distinguishes_readonly_mutation_and_dangerous() {
    assert_eq!(
        classify_network_command(Vendor::CiscoIos, "show ip bgp summary | inc Estab"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::HuaweiVrp, "display bgp peer"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::JuniperJunos, "show route 192.0.2.0/24"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::MikrotikRouterOs, "/ip route print detail"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::FortinetFortiOs, "get system status"),
        NetCmdRisk::ReadOnly
    );

    assert_eq!(
        classify_network_command(Vendor::CiscoIos, "configure terminal"),
        NetCmdRisk::Mutation
    );
    assert_eq!(
        classify_network_command(
            Vendor::MikrotikRouterOs,
            "/ip route add dst-address=0.0.0.0/0 gateway=10.0.0.1"
        ),
        NetCmdRisk::Mutation
    );
    assert_eq!(
        classify_network_command(Vendor::CiscoIos, "show run; reload"),
        NetCmdRisk::Dangerous
    );
    assert_eq!(
        classify_network_command(Vendor::HuaweiVrp, "reset saved-configuration"),
        NetCmdRisk::Dangerous
    );
    assert_eq!(
        classify_network_command(Vendor::JuniperJunos, "request system reboot"),
        NetCmdRisk::Dangerous
    );
    assert_eq!(
        classify_network_command(Vendor::MikrotikRouterOs, "/system reset-configuration"),
        NetCmdRisk::Dangerous
    );
    assert_eq!(
        classify_network_command(Vendor::FortinetFortiOs, "execute factoryreset"),
        NetCmdRisk::Dangerous
    );
    assert_eq!(
        classify_network_command(Vendor::CiscoIos, "shutdown"),
        NetCmdRisk::Dangerous
    );
    assert_eq!(
        classify_network_command(Vendor::CiscoIos, "no shutdown"),
        NetCmdRisk::Mutation
    );
}

#[test]
fn vendor_disable_paging_cmds_match_platforms() {
    assert_eq!(
        Vendor::CiscoIos.disable_paging_cmd(),
        Some("terminal length 0")
    );
    assert_eq!(
        Vendor::HuaweiVrp.disable_paging_cmd(),
        Some("screen-length 0 temporary")
    );
    assert_eq!(
        Vendor::JuniperJunos.disable_paging_cmd(),
        Some("set cli screen-length 0")
    );
    assert_eq!(Vendor::MikrotikRouterOs.disable_paging_cmd(), None);
}

#[test]
fn vendor_table_names_aliases_prompts_markers_and_roles() {
    // Every vendor has one row, its name and aliases parse back to it,
    // and serde writes the same name.
    for p in VENDOR_PROFILES {
        assert_eq!(Vendor::parse(p.name), Some(p.vendor), "{}", p.name);
        assert_eq!(p.vendor.as_str(), p.name);
        assert_eq!(
            serde_json::to_string(&p.vendor).unwrap(),
            format!("\"{}\"", p.name)
        );
        for a in p.aliases {
            assert_eq!(Vendor::parse(a), Some(p.vendor), "{a}");
        }
    }
    for (raw, v) in [
        ("MA5608T", Vendor::HuaweiOlt),
        ("huawei-smartax", Vendor::HuaweiOlt),
        ("zxan", Vendor::ZteOlt),
        ("vsol", Vendor::VsolOlt),
        ("V1600G", Vendor::VsolOlt),
        ("edgerouter", Vendor::VyOS),
    ] {
        assert_eq!(Vendor::parse(raw), Some(v), "{raw}");
    }

    let prompt = |v: Vendor, l: &str| v.prompt_regex().unwrap().is_match(l);
    assert!(prompt(Vendor::HuaweiOlt, "MA5800-X7>"));
    assert!(prompt(Vendor::HuaweiOlt, "MA5800-X7(config-if-gpon-0/1)#"));
    assert!(!prompt(Vendor::HuaweiOlt, "MA5800-X7#display board 0"));
    assert!(prompt(Vendor::ZteOlt, "ZXAN(config)#"));
    assert!(prompt(Vendor::ZteOlt, "C320-OLT>"));
    assert!(prompt(Vendor::ParksOlt, "Parks(config)#"));
    assert!(prompt(Vendor::VsolOlt, "V1600G(config-pon-0/1)#"));
    assert!(prompt(Vendor::VsolOlt, "OLT|POP-1#"));
    assert!(prompt(Vendor::FiberHomeOlt, r"Admin\service#"));
    assert!(prompt(Vendor::FiberHomeOlt, "User>"));
    assert!(prompt(
        Vendor::DatacomDmos,
        "DM4610(config-gigabit-ethernet-1/1/1)#"
    ));
    assert!(prompt(Vendor::VyOS, "ubnt@erx:~$"));
    assert!(Vendor::Generic.prompt_regex().is_none());

    assert_eq!(
        Vendor::MikrotikRouterOs.end_marker_cmd("M").as_deref(),
        Some(":put \"M\"")
    );
    assert_eq!(Vendor::Linux.end_marker_cmd("M").as_deref(), Some("echo M"));
    assert_eq!(Vendor::ZteOlt.end_marker_cmd("M"), None);
    assert_eq!(
        default_backup_command_for_vendor(Some("vsol")),
        "show running-config"
    );
    assert_eq!(
        classify_network_command(Vendor::VsolOlt, "show onu info"),
        NetCmdRisk::ReadOnly
    );

    assert!(DeviceRole::parse("olt").unwrap().is_critical());
    assert!(DeviceRole::parse("bras").unwrap().is_critical());
    assert!(!DeviceRole::parse("switch").unwrap().is_critical());
    assert!(!DeviceRole::parse("onu").unwrap().is_critical());
}

#[test]
fn net_diff_groups_by_stanza_generates_rollback_and_respects_sanitize_flag() {
    let before = r#"
! Last configuration change at 12:00:00 UTC
ntp clock-period 17179869
hostname CORE-01
snmp-server community MinhaComunidadePrivada RO
interface GigabitEthernet0/0/1
 description Link-Operadora-A
 ip address 10.10.10.1 255.255.255.252
 no shutdown
router bgp 65001
 neighbor 10.10.10.2 remote-as 65002
 neighbor 10.10.10.2 password 7 SegredoBGP123
"#;
    let after = r#"
! Last configuration change at 14:30:00 UTC
ntp clock-period 17199999
hostname CORE-01
snmp-server community MinhaComunidadeNova RO
interface GigabitEthernet0/0/1
 description Link-Operadora-A-Upgrade
 ip address 10.10.10.1 255.255.255.252
 ip mtu 1500
 no shutdown
router bgp 65001
 neighbor 10.10.10.2 remote-as 65099
 neighbor 10.10.10.2 password 7 SegredoBGPNovo
"#;

    // Default sanitize_secrets=false preserves 100% of secrets for full consulting visibility
    let full = compute_hierarchical_net_diff(before, after, None, false);
    assert!(full.contains("SegredoBGPNovo"), "{full}");
    assert!(full.contains("MinhaComunidadeNova"), "{full}");
    assert!(
        full.contains("[~ bloco: interface GigabitEthernet0/0/1]"),
        "{full}"
    );
    assert!(full.contains("+ ip mtu 1500"), "{full}");
    assert!(full.contains("### Rollback Sugerido"), "{full}");
    assert!(full.contains("no ip mtu 1500"), "{full}");

    // Huawei VRP rollback uses `undo` and `quit`
    let vrp = compute_hierarchical_net_diff(before, after, Some(Vendor::HuaweiVrp), false);
    assert!(vrp.contains("undo ip mtu 1500"), "{vrp}");
    assert!(vrp.contains("\nquit"), "{vrp}");

    // Opt-in sanitize_secrets=true masks secrets for external report sharing
    let sanitized = compute_hierarchical_net_diff(before, after, None, true);
    assert!(!sanitized.contains("SegredoBGPNovo"), "{sanitized}");
    assert!(!sanitized.contains("MinhaComunidadeNova"), "{sanitized}");
    assert!(sanitized.contains("<REDACTED>"), "{sanitized}");

    // Forward remediation plan (before -> after) accompanies rollback (after -> before)
    assert!(
        full.contains("### Remediação Sugerida (aplicar before -> after)"),
        "{full}"
    );
    let rem_pos = full.find("### Remediação Sugerida").unwrap();
    let rb_pos = full.find("### Rollback Sugerido").unwrap();
    let rem_slice = &full[rem_pos..rb_pos];
    assert!(rem_slice.contains("ip mtu 1500"), "{rem_slice}");
    assert!(
        rem_slice.contains("no description Link-Operadora-A")
            && rem_slice.contains("description Link-Operadora-A-Upgrade"),
        "{rem_slice}"
    );
}

#[test]
fn net_probe_detects_open_port_banner_and_closed_port() {
    use std::io::Write;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let open_port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            let _ = sock.write_all(b"SSH-2.0-ROSSSH\r\n");
        }
    });

    // Bound without listening: refused, and no other test can take it (a
    // port freed with drop() comes straight back to the next bind on
    // Windows, and then answered as open).
    let reserved =
        socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    let any: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
    reserved.bind(&any.into()).unwrap();
    let closed_port = reserved.local_addr().unwrap().as_socket().unwrap().port();

    let rows = probe_hosts_tcp(
        &["127.0.0.1".to_string()],
        &[open_port, closed_port],
        Duration::from_millis(800),
        true,
    );
    assert_eq!(rows.len(), 2);
    let open_row = rows.iter().find(|r| r.port == open_port).unwrap();
    assert!(open_row.open);
    assert!(open_row.rtt_ms.is_some());
    assert!(
        open_row.detail.contains("SSH-2.0-ROSSSH"),
        "{:?}",
        open_row.detail
    );

    let closed_row = rows.iter().find(|r| r.port == closed_port).unwrap();
    assert!(!closed_row.open);
}

#[test]
fn telnet_and_serial_builders_validate_and_format_commands() {
    let mut dev = DeviceEntry {
        name: "olt-01".into(),
        host: "10.0.0.50".into(),
        port: 23,
        user: "admin".into(),
        transport: DeviceTransport::Telnet,
        ..Default::default()
    };
    assert_eq!(
        build_connect_command(&dev).unwrap(),
        "telnet://10.0.0.50:23"
    );

    dev.transport = DeviceTransport::Ssh;
    let ssh_cmd = build_connect_command(&dev).unwrap();
    assert!(
        ssh_cmd.contains("StrictHostKeyChecking=accept-new"),
        "{ssh_cmd}"
    );

    dev.transport = DeviceTransport::Serial;
    dev.serial_port = Some("COM4".into());
    dev.baud_rate = 115200;
    let win_ser = build_connect_command(&dev).unwrap();
    assert!(win_ser.contains("'COM4',115200"), "{win_ser}");

    dev.serial_port = Some("/dev/ttyUSB0".into());
    dev.baud_rate = 9600;
    let nix_ser = build_connect_command(&dev).unwrap();
    assert!(nix_ser.contains("/dev/ttyUSB0 9600"), "{nix_ser}");

    dev.serial_port = Some("COM4;calc".into());
    assert!(build_connect_command(&dev).is_err());
    dev.serial_port = Some("/dev/ttyUSB0;rm".into());
    assert!(build_connect_command(&dev).is_err());
}

/// A router on a local socket (telnet transport, no IAC): prompt, then
/// per command: `route check` loops a RouterOS monitor frame until `q`;
/// `/slow` prints changing lines until Ctrl+C; `show run` pages three
/// times on ` --More-- `; anything else answers `ok: <cmd>`.
fn fake_router(prompt: &'static str) -> u16 {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else { return };
        s.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        // Err: connection gone; Ok(None): nothing typed yet.
        let key = |s: &mut std::net::TcpStream| -> std::result::Result<Option<u8>, ()> {
            let mut b = [0u8; 1];
            match s.read(&mut b) {
                Ok(0) => Err(()),
                Ok(_) => Ok(Some(b[0])),
                Err(_) => Ok(None),
            }
        };
        let wait_for = |s: &mut std::net::TcpStream,
                        want: u8,
                        tick: &mut dyn FnMut(&mut std::net::TcpStream)| {
            let until = std::time::Instant::now() + Duration::from_secs(30);
            while std::time::Instant::now() < until {
                match key(s) {
                    Err(()) => return false,
                    Ok(Some(b)) if b == want => return true,
                    _ => tick(s),
                }
            }
            false
        };
        let _ = s.write_all(prompt.as_bytes());
        let mut line = Vec::new();
        // `shutdown` takes Gi0/1 down in `show ip interface brief`
        // until `no shutdown` (net_change snapshot test).
        let mut gi1_down = false;
        loop {
            let b = match key(&mut s) {
                Err(()) => return,
                Ok(None) => continue,
                Ok(Some(b)) => b,
            };
            if b != b'\r' && b != b'\n' {
                line.push(b);
                continue;
            }
            if line.is_empty() {
                continue;
            }
            let cmd = String::from_utf8_lossy(&std::mem::take(&mut line)).to_string();
            let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
            if cmd.contains("route check") {
                let ok = wait_for(&mut s, b'q', &mut |s| {
                    let _ = s.write_all(
                            b"      status: ok\r\n   interface: sfp-sfpplus1\r\n     nexthop: 1.2.6.1\r\n-- [Q quit|D dump|C-z pause]\r\n",
                        );
                });
                if !ok {
                    return;
                }
            } else if cmd.starts_with("/slow") {
                let mut n = 0;
                if !wait_for(&mut s, 3, &mut |s| {
                    n += 1;
                    let _ = s.write_all(format!("aguardando {n}\r\n").as_bytes());
                    std::thread::sleep(Duration::from_millis(200));
                }) {
                    return;
                }
                let _ = s.write_all(b"^C\r\n");
            } else if cmd == "show run" {
                for page in 0..3 {
                    let _ = s.write_all(
                        format!("linha {page}a\r\nlinha {page}b\r\n --More-- ").as_bytes(),
                    );
                    if !wait_for(&mut s, b' ', &mut |_| {}) {
                        return;
                    }
                }
                let _ = s.write_all(b"\r\nend\r\n");
            } else if cmd == "sh clock" {
                let _ = s.write_all(b"*12:30:45.123 UTC Wed Dec 2 2026\r\n");
            } else if cmd.starts_with("show ip interface brief") {
                let gi1 = if gi1_down {
                    "administratively down down    "
                } else {
                    "up                    up      "
                };
                let _ = s.write_all(
                        format!(
                            "Interface              IP-Address      OK? Method Status                Protocol\r\n\
                             GigabitEthernet0/0     10.0.0.1        YES NVRAM  up                    up      \r\n\
                             GigabitEthernet0/1     10.0.1.1        YES NVRAM  {gi1}\r\n"
                        )
                        .as_bytes(),
                    );
            } else if cmd == "shutdown" || cmd == "no shutdown" {
                gi1_down = cmd == "shutdown";
                let _ = s.write_all(format!("ok: {cmd}\r\n").as_bytes());
            } else if let Some(x) = cmd
                .strip_prefix(":put \"")
                .and_then(|r| r.strip_suffix('"'))
            {
                let _ = s.write_all(format!("{x}\r\n").as_bytes());
            } else {
                let _ = s.write_all(format!("ok: {cmd}\r\n").as_bytes());
            }
            let _ = s.write_all(prompt.as_bytes());
        }
    });
    port
}

pub(super) fn with_fake_router(
    prompt: &'static str,
    vendor: &str,
    f: impl FnOnce(&str, &CallCtx<'_>, &Exec<'_>),
) {
    let port = fake_router(prompt);
    let ws = std::env::current_dir().unwrap();
    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        &ws,
    );
    let ctx = CallCtx {
        workspace: &ws,
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(60),
        timeout: Duration::from_secs(60),
        host: &host,
    };
    let target = format!("telnet://127.0.0.1:{port}");
    let (id, _, alive) = terminal::open_with_meta(
        OpenSpec {
            command: &target,
            cwd: &ws,
            expect: None,
            timeout_dur: Duration::from_secs(5),
            auto_page: true,
            secrets: Vec::new(),
            vendor: Some(vendor.into()),
            device: None,
            host: None,
            role: None,
            client: None,
            vpn: None,
            transport: Some("telnet".into()),
            login_key: None,
            ephemeral: false,
        },
        &exec,
    )
    .unwrap();
    assert!(alive);
    f(&id, &ctx, &exec);
    let _ = terminal::close_terminal(&id);
}

/// A RouterOS on a local socket that behaves like a real one over ssh:
/// the echo comes in two pieces with the prompt redrawn in the middle
/// (`/ip fir\r[admin@MK] > /ip firewall ...`) and a pause right after the
/// redrawn prompt; each answer takes 30 ms; a `print` without
/// `without-paging` stops every 60 lines on `-- [Q quit|D dump|down]`
/// until a space comes back. `/ip route print` has 600 rows, other
/// commands 5. Every answer ends with `fim: <cmd>`.
fn fake_routeros() -> u16 {
    use std::io::{Read, Write};
    const PROMPT: &[u8] = b"[admin@MK] > ";
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else { return };
        let _ = s.set_nodelay(true);
        let _ = s.write_all(PROMPT);
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        while let Ok(1) = s.read(&mut b) {
            if b[0] != b'\r' && b[0] != b'\n' {
                line.push(b[0]);
                continue;
            }
            if line.is_empty() {
                continue;
            }
            let cmd = String::from_utf8_lossy(&std::mem::take(&mut line)).to_string();
            let cut = cmd.len().min(7);
            let _ = s.write_all(format!("{}\r", &cmd[..cut]).as_bytes());
            let _ = s.write_all(PROMPT);
            std::thread::sleep(Duration::from_millis(150));
            let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
            std::thread::sleep(Duration::from_millis(30));
            if let Some(x) = cmd
                .strip_prefix(":put \"")
                .and_then(|r| r.strip_suffix('"'))
            {
                let _ = s.write_all(format!("{x}\r\n").as_bytes());
                let _ = s.write_all(PROMPT);
                continue;
            }
            let rows = if cmd.contains("route print") { 600 } else { 5 };
            let paged = cmd.contains("print") && !cmd.contains("without-paging");
            for i in 0..rows {
                if paged && i > 0 && i % 60 == 0 {
                    let _ = s.write_all(b"-- [Q quit|D dump|down]");
                    loop {
                        match s.read(&mut b) {
                            Ok(1) if b[0] == b' ' => break,
                            Ok(1) => {}
                            _ => return,
                        }
                    }
                    std::thread::sleep(Duration::from_millis(30));
                    let _ = s.write_all(b"\r\x1b[K");
                }
                let _ = s.write_all(
                    format!("{i:>4}   dst-address=10.0.{i}.0/24 gateway=1.2.6.1 distance=1\r\n")
                        .as_bytes(),
                );
            }
            let _ = s.write_all(format!("fim: {cmd}\r\n").as_bytes());
            let _ = s.write_all(PROMPT);
        }
    });
    port
}

#[test]
fn a_batch_of_six_routeros_prints_ends_on_the_prompt_fast() {
    let port = fake_routeros();
    let ws = std::env::current_dir().unwrap();
    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        &ws,
    );
    let ctx = CallCtx {
        workspace: &ws,
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(60),
        timeout: Duration::from_secs(60),
        host: &host,
    };
    let target = format!("telnet://127.0.0.1:{port}");
    let (id, _, _) = terminal::open_with_meta(
        OpenSpec {
            command: &target,
            cwd: &ws,
            expect: None,
            timeout_dur: Duration::from_secs(5),
            auto_page: true,
            secrets: Vec::new(),
            vendor: Some("mikrotik_router_os".into()),
            device: None,
            host: None,
            role: None,
            client: None,
            vpn: None,
            transport: Some("telnet".into()),
            login_key: None,
            ephemeral: false,
        },
        &exec,
    )
    .unwrap();
    let cmds = [
        "/ip firewall filter print terse",
        "/ip firewall nat print terse",
        "/ip route print terse",
        "/interface print",
        "/ip address print",
        "/system resource print",
    ];
    let started = std::time::Instant::now();
    let out = terminal_batch(&json!({"id": id, "commands": cmds}), &ctx, &exec).unwrap();
    let took = started.elapsed();
    let _ = terminal::close_terminal(&id);
    eprintln!("lote de 6 comandos no RouterOS falso: {took:?}");
    // Every section holds its own answer and only its own.
    let sections: Vec<&str> = out.split("### ").skip(1).collect();
    assert_eq!(sections.len(), 6, "{out}");
    for (sec, cmd) in sections.iter().zip(cmds) {
        // The header is what was sent (`print` gets `without-paging`).
        let sent = sec.lines().next().unwrap();
        assert!(
            sent.starts_with(&cmd[..cmd.find(" print").unwrap()]),
            "{sec}"
        );
        assert!(sec.contains(&format!("fim: {sent}")), "{cmd}: {sec}");
        assert_eq!(sec.matches("fim: ").count(), 1, "{cmd}: {sec}");
    }
    assert!(out.contains(" 599   dst-address=10.0.599.0/24"), "{out}");
    assert!(!out.contains("__ZB_END_"), "{out}");
    // The end marker costs one more round trip per command (here the
    // 150 ms redraw of its echo): ~2.5 s locally, ~5 s on the macOS CI
    // runner. The ceiling catches the old silence waits (2 s per
    // command, 12 s+), not runner speed.
    assert!(took < Duration::from_secs(8), "{took:?}");
}

/// RouterOS on a local socket as a real CCR (7.24) looks over ssh.
/// Without console options the echo is redrawn with the prompt in the
/// middle (`/ip firewall con\r[admin@Edgelink] > /ip firewall ...`) and
/// cut at 48 columns with the line's end drawn over it; a login name
/// ending in `+cet511w4098h` (dumb, 511 columns) gets the plain echo.
/// One line at a time (what is typed meanwhile waits), Ctrl+C clears the
/// line. `connection print count-only` takes 8 s and ignores Ctrl+C/`q`,
/// then prints `1`; `:put "X"` prints X; anything else `ok: <cmd>`.
/// `login`: asks `Login:`/`Password:` and records the name typed.
fn fake_routeros_cli(login: Option<std::sync::Arc<std::sync::Mutex<String>>>) -> u16 {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    const PROMPT: &str = "[admin@Edgelink] > ";
    const COLS: usize = 48;
    fn read_line(s: &mut TcpStream) -> Option<String> {
        let (mut line, mut b) = (Vec::new(), [0u8; 1]);
        loop {
            if !matches!(s.read(&mut b), Ok(1)) {
                return None;
            }
            match b[0] {
                b'\r' | b'\n' if !line.is_empty() => {
                    return Some(String::from_utf8_lossy(&line).into())
                }
                b'\r' | b'\n' => {}
                3 => {
                    line.clear();
                    let _ = s.write_all(format!("\r\n{PROMPT}").as_bytes());
                }
                c => line.push(c),
            }
        }
    }
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else { return };
        let _ = s.set_nodelay(true);
        let mut dumb = false;
        if let Some(seen) = &login {
            let _ = s.write_all(b"Login: ");
            let Some(user) = read_line(&mut s) else {
                return;
            };
            dumb = user.ends_with("+cet511w4098h");
            *seen.lock().unwrap() = user;
            let _ = s.write_all(b"Password: ");
            if read_line(&mut s).is_none() {
                return;
            }
            let _ = s.write_all(b"\r\n");
        }
        let _ = s.write_all(PROMPT.as_bytes());
        while let Some(cmd) = read_line(&mut s) {
            if dumb {
                let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
            } else {
                let first = &cmd[..cmd.len().min(24)];
                let _ = s.write_all(format!("{first}\r{PROMPT}").as_bytes());
                std::thread::sleep(Duration::from_millis(150));
                let shown = &cmd[..cmd.len().min(COLS)];
                let end = if cmd.len() > COLS {
                    &cmd[cmd.len() - 2..]
                } else {
                    ""
                };
                let _ = s.write_all(format!("{shown}\r{end}\r\n").as_bytes());
            }
            let answer = if let Some(x) = cmd
                .strip_prefix(":put \"")
                .and_then(|r| r.strip_suffix('"'))
            {
                x.to_string()
            } else if cmd.contains("connection print count-only") {
                std::thread::sleep(Duration::from_secs(8));
                "1".into()
            } else {
                format!("ok: {cmd}")
            };
            let _ = s.write_all(format!("{answer}\r\n{PROMPT}").as_bytes());
        }
    });
    port
}

/// Workspace, bypass policy and a 60 s deadline for a test call.
fn with_env(f: impl FnOnce(&CallCtx<'_>, &Exec<'_>)) {
    let ws = std::env::current_dir().unwrap();
    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        &ws,
    );
    let ctx = CallCtx {
        workspace: &ws,
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(60),
        timeout: Duration::from_secs(60),
        host: &host,
    };
    f(&ctx, &exec);
}

#[test]
fn routeros_login_asks_for_a_dumb_wide_console() {
    let mut dev = DeviceEntry {
        host: "10.0.0.1".into(),
        user: "admin".into(),
        vendor: Vendor::MikrotikRouterOs,
        ..Default::default()
    };
    let ssh = |d: &DeviceEntry| build_ssh_command(d).unwrap();
    assert!(
        ssh(&dev).ends_with(" admin+cet511w4098h@10.0.0.1"),
        "{}",
        ssh(&dev)
    );
    dev.user = "admin+ct80w".into();
    assert!(
        ssh(&dev).ends_with(" admin+ct80w@10.0.0.1"),
        "{}",
        ssh(&dev)
    );
    dev.user = "admin".into();
    dev.vendor = Vendor::CiscoIos;
    assert!(ssh(&dev).ends_with(" admin@10.0.0.1"), "{}", ssh(&dev));

    // Telnet: the name typed carries the options; the device answers
    // with a plain echo, no prompt redrawn inside it.
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let port = fake_routeros_cli(Some(seen.clone()));
    with_env(|ctx, exec| {
        let out = net_connect(
            &json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                        "user": "joao", "password": "senha-teste",
                        "vendor": "mikrotik", "remember": false}),
            ctx,
            exec,
        )
        .unwrap();
        let id = out.split_whitespace().next().unwrap().to_string();
        assert_eq!(*seen.lock().unwrap(), "joao+cet511w4098h", "{out}");
        assert!(!out.contains("senha-teste"), "{out}");
        let cmd = "/ip firewall address-list print without-paging terse where address=1.2.3.250";
        let res = terminal_batch(&json!({"id": id, "commands": [cmd]}), ctx, exec).unwrap();
        let _ = terminal::close_terminal(&id);
        assert!(res.contains(&format!("ok: {cmd}")), "{res}");
        assert!(!res.contains("Edgelink] > /ip"), "{res}");
    });
}

/// The batch measured on a CCR1036 (RouterOS 7.24.2, ssh without console
/// options): prompt redrawn inside the echo, echo cut at the terminal
/// width, and a conntrack count that answers after 8 s with a 5 s
/// deadline. Every section keeps its own answer.
#[test]
fn a_routeros_batch_with_a_slow_command_keeps_each_output_in_place() {
    let port = fake_routeros_cli(None);
    with_env(|ctx, exec| {
        let target = format!("telnet://127.0.0.1:{port}");
        let (id, _, _) = terminal::open_with_meta(
            OpenSpec {
                command: &target,
                cwd: ctx.workspace,
                expect: None,
                timeout_dur: Duration::from_secs(5),
                auto_page: true,
                secrets: Vec::new(),
                vendor: Some("mikrotik_router_os".into()),
                device: None,
                host: None,
                role: None,
                client: None,
                vpn: None,
                transport: Some("telnet".into()),
                login_key: None,
                ephemeral: false,
            },
            exec,
        )
        .unwrap();
        let slow = r#"/ip firewall connection print count-only where dst-address~"1.2.6.6""#;
        let cmds = [
            "/system identity print without-paging",
            "/ip route print without-paging terse where dst-address=1.2.3.248/30",
            slow,
            "/ip firewall address-list print without-paging terse where address=1.2.3.250",
            "/ip firewall nat print without-paging terse where src-address=1.2.3.250",
            "/ip firewall mangle print terse without-paging",
            "/ip address print without-paging terse",
            "/interface print without-paging terse where running",
            "/ip firewall filter print without-paging terse where chain=forward",
            "/system resource print without-paging",
        ];
        let items: Vec<Value> = cmds
            .iter()
            .map(|c| {
                if *c == slow {
                    json!({"cmd": c, "timeout_secs": 5})
                } else {
                    json!(c)
                }
            })
            .collect();
        let started = std::time::Instant::now();
        let out = terminal_batch(&json!({"id": id, "commands": items}), ctx, exec).unwrap();
        let took = started.elapsed();
        let _ = terminal::close_terminal(&id);
        eprintln!("lote de 10 com um lento (8 s, prazo 5 s): {took:?}\n{out}");
        let sections: Vec<&str> = out.split("### ").skip(1).collect();
        assert_eq!(sections.len(), 10, "{out}");
        for (sec, cmd) in sections.iter().zip(cmds) {
            let (head, body) = sec.split_once('\n').unwrap();
            assert_eq!(head, cmd, "{out}");
            if cmd == slow {
                assert_eq!(body.lines().next(), Some("1"), "{sec}");
            } else {
                assert_eq!(body.lines().next(), Some(&*format!("ok: {cmd}")), "{sec}");
            }
            assert!(!body.contains("Edgelink]"), "{sec}");
            assert!(!body.contains("__ZB_END_"), "{sec}");
        }
        assert!(took < Duration::from_secs(20), "{took:?}");
    });
}

#[test]
fn a_dropped_device_session_reopens_under_the_same_id() {
    use std::io::{Read, Write};
    // Answers one command per connection, then hangs up (ssh timeout).
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for n in 1..=2 {
            let Ok((mut s, _)) = l.accept() else { return };
            let _ = s.write_all(b"[admin@MK] > ");
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            while let Ok(1) = s.read(&mut b) {
                if b[0] == b'\r' && !line.is_empty() {
                    let cmd = String::from_utf8_lossy(&line).to_string();
                    let _ = s.write_all(
                        format!("{cmd}\r\nconexão {n}: {cmd}\r\n[admin@MK] > ").as_bytes(),
                    );
                    std::thread::sleep(Duration::from_millis(100));
                    break;
                }
                if b[0] != b'\r' && b[0] != b'\n' {
                    line.push(b[0]);
                }
            }
        }
    });
    let ws = std::env::current_dir().unwrap();
    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        &ws,
    );
    let ctx = CallCtx {
        workspace: &ws,
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(30),
        timeout: Duration::from_secs(30),
        host: &host,
    };
    let out = net_connect(
        &json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                    "vendor": "mikrotik", "remember": false}),
        &ctx,
        &exec,
    )
    .unwrap();
    let id = out.split_whitespace().next().unwrap().to_string();
    let first = terminal_batch(
        &json!({"id": id, "commands": ["/system identity print"]}),
        &ctx,
        &exec,
    )
    .unwrap();
    assert!(first.contains("conexão 1:"), "{first}");
    // The device hung up; the next call reopens it, same id.
    std::thread::sleep(Duration::from_millis(400));
    let again = terminal_batch(
        &json!({"id": id, "commands": ["/ip address print"]}),
        &ctx,
        &exec,
    )
    .unwrap();
    assert!(
        again.starts_with(&format!(
            "[terminal {id} reaberto: a sessão anterior tinha caído]"
        )),
        "{again}"
    );
    assert!(again.contains("conexão 2:"), "{again}");
    // Closed on purpose: never reopened, the error lists what is open.
    terminal::close_terminal(&id).unwrap();
    let err = terminal_batch(
        &json!({"id": id, "commands": ["/ip address print"]}),
        &ctx,
        &exec,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("chame net_connect de novo"), "{err}");
    assert!(err.contains("abertos:"), "{err}");
}

/// A second `net_connect` to a device with a live session takes that
/// session (no login); `new_session` logs in again; a closed session is
/// not taken.
#[test]
fn net_connect_reuses_a_live_session_unless_new_session() {
    use std::io::{Read, Write};
    // Every connection is a login: `R1# `, then echoes each line.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let logins = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = logins.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { return };
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::spawn(move || {
                let _ = s.write_all(b"R1# ");
                let mut b = [0u8; 1];
                while let Ok(1) = s.read(&mut b) {
                    if b[0] == b'\r' {
                        let _ = s.write_all(b"\r\nR1# ");
                    }
                }
            });
        }
    });
    with_env(|ctx, exec| {
        let args = json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                              "vendor": "cisco_ios", "remember": false,
                              "disable_paging": false});
        let id_of = |out: &str| out.split_whitespace().next().unwrap().to_string();
        let first = net_connect(&args, ctx, exec).unwrap();
        let id = id_of(&first);
        let again = net_connect(&args, ctx, exec).unwrap();
        assert_eq!(id_of(&again), id, "{again}");
        assert!(
            again.contains(&format!("reused live session {id}")),
            "{again}"
        );
        assert!(again.contains("vendor=cisco_ios"), "{again}");
        assert_eq!(logins.load(std::sync::atomic::Ordering::SeqCst), 1);

        let mut fresh_args = args.clone();
        fresh_args["new_session"] = json!(true);
        let fresh = net_connect(&fresh_args, ctx, exec).unwrap();
        let fresh_id = id_of(&fresh);
        assert_ne!(fresh_id, id, "{fresh}");
        assert!(!fresh.contains("reused"), "{fresh}");
        assert_eq!(logins.load(std::sync::atomic::Ordering::SeqCst), 2);

        terminal::close_terminal(&id).unwrap();
        terminal::close_terminal(&fresh_id).unwrap();
        let after = net_connect(&args, ctx, exec).unwrap();
        let after_id = id_of(&after);
        assert!(![&id, &fresh_id].contains(&&after_id), "{after}");
        assert!(!after.contains("reused"), "{after}");
        assert_eq!(logins.load(std::sync::atomic::Ordering::SeqCst), 3);
        let _ = terminal::close_terminal(&after_id);
    });
}

/// What is typed into a device session is shown with its terminal, so the
/// policy always asks and the network classifier decides (not the local
/// shell's rules, which call `hostname X` harmless).
#[test]
fn terminal_send_on_a_device_is_judged_as_a_device_command() {
    with_fake_router("R1# ", "cisco_ios", |id, ctx, _| {
        let tool = terminal::all()
            .into_iter()
            .find(|t| t.spec().name == "terminal_send")
            .unwrap();
        let act = tool
            .action(&json!({"id": id, "input": "hostname CORE-X"}), ctx)
            .unwrap();
        let Some(Action::Shell(text)) = act else {
            panic!("expected a shell action");
        };
        assert!(text.starts_with(&format!("[{id}: ")), "{text}");
        assert!(text.ends_with("hostname CORE-X"), "{text}");
    });
}

#[test]
fn batch_stops_routeros_monitor_and_slow_command_then_moves_on() {
    with_fake_router("[admin@MK] > ", "mikrotik_router_os", |id, ctx, exec| {
        let started = std::time::Instant::now();
        let out = terminal_batch(
            &json!({"id": id, "commands": [
                "/ip route check 1.2.6.6",
                {"cmd": "/slow print", "timeout_secs": 2},
                "/system identity print"
            ]}),
            ctx,
            exec,
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(15), "{out}");
        let check = out.split("### /slow").next().unwrap();
        assert_eq!(check.matches("status: ok").count(), 1, "{out}");
        assert!(!check.contains("Q quit"), "{out}");
        assert!(
            check.contains("[saída contínua interrompida pelo Zerith após"),
            "{out}"
        );
        assert!(out.contains("[tempo esgotado após 2s"), "{out}");
        assert!(out.contains("aguardando 1"), "{out}");
        assert!(out.contains("ok: /system identity print"), "{out}");
    });
}

#[test]
fn conntrack_print_gets_a_longer_default_deadline() {
    let ros = Vendor::MikrotikRouterOs;
    assert_eq!(
        slow_command_secs(ros, "/ip firewall connection print where dst-port=5514"),
        Some(120)
    );
    assert_eq!(
        slow_command_secs(ros, "/ip/firewall/connection/print count-only"),
        Some(120)
    );
    assert_eq!(slow_command_secs(ros, "/ip firewall filter print"), None);
    assert_eq!(
        slow_command_secs(Vendor::CiscoIos, "show ip firewall connection print"),
        None
    );
    assert_eq!(
        slow_command_secs(Vendor::JuniperJunos, "commit confirmed 3"),
        Some(180)
    );
    assert_eq!(slow_command_secs(Vendor::CiscoXr, "commit"), Some(180));
    assert_eq!(
        slow_command_secs(Vendor::CiscoXr, "show commit changes"),
        None
    );
}

/// The five NX-OS batches the Globenet Nexus refused: a spaced or
/// piped `include` pattern goes quoted, a single word stays as typed.
#[test]
fn nxos_include_patterns_are_quoted() {
    let nx = Vendor::CiscoNxos;
    let p = |c| prepare_network_command(nx, c).unwrap().0;
    assert_eq!(
        p("show interface ethernet1/3 transceiver details | include Rx Power"),
        r#"show interface ethernet1/3 transceiver details | include "Rx Power""#
    );
    assert_eq!(
        p("show ip bgp summary | include Peer|45.232"),
        r#"show ip bgp summary | include "Peer|45.232""#
    );
    assert_eq!(
        p("show logging logfile | include 1/3"),
        "show logging logfile | include 1/3"
    );
    assert_eq!(
        p(r#"show int | include "Rx Power""#),
        r#"show int | include "Rx Power""#
    );
    // Other vendors keep their own syntax.
    assert_eq!(
        prepare_network_command(Vendor::CiscoIosXe, "show int | include Rx Power")
            .unwrap()
            .0,
        "show int | include Rx Power"
    );
}

#[test]
fn continuous_commands_get_a_stop_parameter_or_are_refused() {
    let mk = Vendor::MikrotikRouterOs;
    let p = |v, c| prepare_network_command(v, c);
    assert_eq!(
        p(mk, "/ping 8.8.8.8").unwrap(),
        (
            "/ping 8.8.8.8 count=4".into(),
            Some("[ajustado: count=4 acrescentado]".into())
        )
    );
    assert_eq!(p(mk, "/ping 8.8.8.8 count=2").unwrap().1, None);
    assert_eq!(
        p(mk, "/tool torch ether1").unwrap().0,
        "/tool torch ether1 duration=5"
    );
    assert_eq!(
        p(mk, "/interface monitor-traffic ether1").unwrap().0,
        "/interface monitor-traffic ether1 once"
    );
    assert_eq!(
        p(mk, "/interface/ethernet/monitor sfp1").unwrap().0,
        "/interface/ethernet/monitor sfp1 once"
    );
    assert_eq!(
        p(mk, "/tool sniffer quick interface=ether1").unwrap().0,
        "/tool sniffer quick interface=ether1 duration=5"
    );
    let (c, n) = p(mk, "/ip route check 1.2.6.6").unwrap();
    assert_eq!(c, "/ip route check 1.2.6.6");
    assert!(n.unwrap().contains("contínuo"));
    assert!(p(mk, "/log print follow").is_err());
    assert!(p(mk, "/ip firewall connection print follow-only").is_err());
    assert_eq!(
        p(mk, "/ip route print").unwrap(),
        ("/ip route print without-paging".into(), None)
    );
    assert_eq!(
        p(mk, "/ip firewall filter print terse where chain=input")
            .unwrap()
            .0,
        "/ip firewall filter print without-paging terse where chain=input"
    );
    for kept in [
        "/ip route print count-only",
        "/ip route print without-paging",
        ":put [/ip route print as-value]",
        "/ip/route/print",
        "/system identity printer",
    ] {
        assert_eq!(p(mk, kept).unwrap().0, kept);
    }
    assert_eq!(
        p(Vendor::Linux, "ping 10.0.0.1").unwrap().0,
        "ping -c 4 10.0.0.1"
    );
    assert!(p(Vendor::Linux, "tail -f /var/log/syslog").is_err());
    assert_eq!(p(Vendor::CiscoIos, "ping 10.0.0.1").unwrap().1, None);
}

#[test]
fn batch_adjusts_ping_and_refuses_print_follow() {
    with_fake_router("[admin@MK] > ", "mikrotik_router_os", |id, ctx, exec| {
        let out = terminal_batch(
            &json!({"id": id, "commands": ["/log print follow", "/ping 1.1.1.1"]}),
            ctx,
            exec,
        )
        .unwrap();
        assert!(
            out.contains("[não enviado pelo Zerith: `print follow`"),
            "{out}"
        );
        assert!(
            out.contains("### /ping 1.1.1.1 count=4\n[ajustado: count=4 acrescentado]"),
            "{out}"
        );
        assert!(out.contains("ok: /ping 1.1.1.1 count=4"), "{out}");
    });
}

#[test]
fn batch_pages_cisco_more_and_turns_paging_off() {
    with_fake_router("R1#", "cisco_ios", |id, ctx, exec| {
        let out = terminal_batch(
            &json!({"id": id, "commands": ["show run", "show clock"]}),
            ctx,
            exec,
        )
        .unwrap();
        assert!(out.contains("linha 2b") && out.contains("end"), "{out}");
        assert!(out.contains("[paginação automática: 3 páginas]"), "{out}");
        assert!(
            out.contains("[paginação desativada pelo Zerith: terminal length 0]"),
            "{out}"
        );
        assert!(out.contains("ok: show clock"), "{out}");
    });
}

#[test]
fn snapshot_guard_rolls_back_when_an_interface_goes_down() {
    with_fake_router("R1#", "cisco_ios", |id, ctx, exec| {
        let change = |cfg: &str, guard: bool| {
            let out = net_change(
                &json!({
                    "id": id,
                    "config_commands": [cfg],
                    "use_vendor_rollback": false,
                    "rollback_commands": ["no shutdown"],
                    "snapshot_commands": ["show ip interface brief"],
                    "snapshot": true,
                    "snapshot_guard": guard,
                }),
                ctx,
                exec,
            )
            .unwrap();
            serde_json::from_str::<Value>(&out).unwrap()
        };
        // Nothing lost: committed, the diff is empty.
        let v = change("description x", true);
        assert_eq!(v["status"], "committed", "{v}");
        assert_eq!(v["snapshot"]["changed"], false, "{v}");
        // Gi0/1 goes down: the diff says so, and the guard rolls back.
        let v = change("shutdown", true);
        assert_eq!(v["status"], "rolled_back", "{v}");
        let t = &v["snapshot"]["tables"]["show ip interface brief"]["changes"][0];
        assert_eq!(
                t,
                "~ interface=GigabitEthernet0/1: status: up -> administratively down, proto: up -> down",
                // `ip_address` is not part of the key: one line, not gone + new.
                "{v}"
            );
        assert!(v["reasons"][0]
            .as_str()
            .unwrap()
            .starts_with("snapshot_guard: state lost"));
        // Without the guard the same loss is reported, not acted on.
        let v = change("shutdown", false);
        assert_eq!(v["status"], "committed", "{v}");
        assert_eq!(v["snapshot"]["changed"], true, "{v}");
    });
}

#[test]
fn parse_true_turns_a_known_table_into_rows_and_keeps_the_rest_raw() {
    with_fake_router("R1#", "cisco_ios", |id, ctx, exec| {
        let out = terminal_batch(
            &json!({"id": id, "commands": ["sh clock", "show nothing"], "parse": true}),
            ctx,
            exec,
        )
        .unwrap();
        assert!(
            out.contains(
                "### sh clock\n[parsed with TextFSM template cisco_ios_show_clock.textfsm: 1 rows"
            ),
            "{out}"
        );
        assert!(
            out.contains(
                r#"["time","timezone","dayweek","month","day","year"]
["12:30:45.123","UTC","Wed","Dec","2","2026"]"#
            ),
            "{out}"
        );
        assert!(
            out.contains("ok: show nothing\n[not parsed: no TextFSM template"),
            "{out}"
        );
        let send = terminal::all()
            .into_iter()
            .find(|t| t.spec().name == "terminal_send")
            .unwrap();
        let one = send
            .run(
                &json!({"id": id, "input": "sh clock", "parse": true}),
                ctx,
                exec,
            )
            .unwrap();
        assert!(one.contains("[parsed with TextFSM template"), "{one}");
        assert!(!one.contains("R1#"), "{one}");
    });
}

#[test]
fn native_telnet_handshake_logs_in_and_disables_paging_fast() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            // Send Telnet IAC DO TERMINAL-TYPE (FF FD 18), IAC DO NAWS (FF FD 1F) and Username prompt
            let _ =
                sock.write_all(b"\xFF\xFD\x18\xFF\xFD\x1FUser Access Verification\r\nUsername: ");
            let _ = sock.flush();
            let mut reader = BufReader::new(sock.try_clone().unwrap());
            let mut line = String::new();
            // Read line (may contain IAC reply bytes before "netops")
            let _ = reader.read_line(&mut line);
            let _ = sock.write_all(b"Password: ");
            let _ = sock.flush();
            line.clear();
            let _ = reader.read_line(&mut line);
            let _ = sock.write_all(b"\r\nCORE-RTR-01#");
            let _ = sock.flush();
            // The Enter that learns the prompt.
            line.clear();
            let _ = reader.read_line(&mut line);
            let _ = sock.write_all(b"\r\nCORE-RTR-01#");
            let _ = sock.flush();
            line.clear();
            let _ = reader.read_line(&mut line);
            if line.contains("terminal length 0") {
                let _ = sock.write_all(b"CORE-RTR-01#");
                let _ = sock.flush();
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });

    let ws = std::env::current_dir().unwrap();
    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        &ws,
    );
    let ctx = CallCtx {
        workspace: &ws,
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(15),
        timeout: Duration::from_secs(15),
        host: &host,
    };

    let started = std::time::Instant::now();
    let res = net_connect(
        &json!({
            "transport": "telnet",
            "host": "127.0.0.1",
            "port": port,
            "user": "netops",
            "password": "SuperSecretRouterPw",
            "vendor": "cisco_ios",
            "disable_paging": true
        }),
        &ctx,
        &exec,
    )
    .unwrap();
    let elapsed = started.elapsed();

    // The fake closes once it answered: logged in either way.
    assert!(
        res.contains("conectado via telnet") || res.contains("conectou e a sessão caiu via telnet"),
        "{res}"
    );
    assert!(!res.contains("NÃO conectou"), "{res}");
    assert!(res.contains("CORE-RTR-01#"), "{res}");
    assert!(res.contains("[session prompt: CORE-RTR-01#]"), "{res}");
    assert!(
        res.contains("[paginação desativada: terminal length 0]"),
        "{res}"
    );
    assert!(
        !res.contains("SuperSecretRouterPw"),
        "password must be scrubbed from terminal echo: {res}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "telnet handshake took too long: {elapsed:?}"
    );
    let term_id = res.split_whitespace().next().unwrap();
    let _ = crate::terminal::close_terminal(term_id);
}

/// Parks asks for Enter before it asks who is there; without it the first
/// command was typed into the password question.
#[test]
fn a_login_behind_press_return_reaches_the_prompt_without_waiting_it_out() {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else { return };
        let _ = s.write_all(b"\r\n\r\nPress <RETURN> to get started\r\n\r\n");
        let mut asks = ["\r\nUsername: ", "\r\nPassword: ", "\r\nParks# "].into_iter();
        let mut b = [0u8; 1];
        while let Ok(1) = s.read(&mut b) {
            if b[0] == b'\r' {
                let _ = s.write_all(asks.next().unwrap_or("\r\nParks# ").as_bytes());
            }
        }
    });
    with_env(|ctx, exec| {
        let args = json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                          "vendor": "parks_olt", "user": "admin", "password": "x",
                          "remember": false, "disable_paging": false});
        let started = std::time::Instant::now();
        let out = net_connect(&args, ctx, exec).unwrap();
        assert!(out.contains("Parks#"), "{out}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "{:?}",
            started.elapsed()
        );
        let _ = terminal::close_terminal(out.split_whitespace().next().unwrap());
    });
}

/// Asking the CLI for help and wiping the line is how a new firmware is
/// learned: the session must stay usable.
#[test]
fn clearing_a_half_typed_line_does_not_lock_the_session() {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else { return };
        let _ = s.write_all(b"R1# ");
        let mut b = [0u8; 1];
        while let Ok(1) = s.read(&mut b) {
            if b[0] == b'\r' {
                let _ = s.write_all(b"\r\nR1# ");
            }
            if b[0] == b'?' {
                let _ = s.write_all(b"\r\n  onu  Configure onu\r\nR1# no ");
            }
        }
    });
    with_env(|ctx, exec| {
        let args = json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                          "vendor": "cisco_ios", "remember": false, "disable_paging": false});
        let out = net_connect(&args, ctx, exec).unwrap();
        let id = out.split_whitespace().next().unwrap();
        let send = |input: &str, enter: bool| {
            terminal::send_session_command(
                "terminal_send",
                id,
                Some(input),
                None,
                enter,
                None,
                Duration::from_secs(1),
                true,
                exec,
            )
            .unwrap()
            .0
        };
        let help = send("no ?", false);
        assert!(!help.contains("ainda em execução"), "{help}");
        send("\u{15}", false);
        let next = send("show clock", true);
        assert!(!next.contains("não enviado"), "{next}");
        let _ = terminal::close_terminal(id);
    });
}

/// A Parks OLT shows its prompt while it is still writing the configuration.
#[test]
fn a_parks_save_is_only_over_when_the_olt_says_saved() {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else { return };
        let _ = s.write_all(b"PARKS# ");
        let mut b = [0u8; 1];
        let mut line = Vec::new();
        while let Ok(1) = s.read(&mut b) {
            if b[0] != b'\r' {
                line.push(b[0]);
                continue;
            }
            let _ = s.write_all(&line);
            if line.windows(4).any(|w| w == b"copy") {
                let _ = s.write_all(b"\r\n%SYS-6-BUILDCFG: Building Configuration.\r\nPARKS# ");
                std::thread::sleep(Duration::from_millis(1500));
                let _ = s.write_all(b"\r\n%SYS-5: Configuration saved.\r\n\r\nPARKS# ");
            } else {
                let _ = s.write_all(b"\r\nPARKS# ");
            }
            line.clear();
        }
    });
    with_env(|ctx, exec| {
        let args = json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                          "vendor": "parks_olt", "remember": false, "disable_paging": false});
        let out = net_connect(&args, ctx, exec).unwrap();
        let id = out.split_whitespace().next().unwrap();
        let saved = terminal::send_session_command(
            "terminal_send",
            id,
            Some("copy running-config startup-config"),
            None,
            true,
            None,
            Duration::from_secs(20),
            true,
            exec,
        )
        .unwrap()
        .0;
        assert!(saved.contains("Configuration saved"), "{saved}");
        let _ = terminal::close_terminal(id);
    });
}

#[test]
fn the_login_regex_stops_on_prompts_and_questions_not_on_banners() {
    let re = Regex::new(LOGIN_EXPECT).unwrap();
    for done in [
        "Username:",
        "\r\nPress <RETURN> to get started\r\n\r\n",
        "User Access Verification\r\nUsername: ",
        ">>User name:",
        "login as: ",
        "admin@10.0.0.1's password: ",
        "R1#",
        "banner\nR1>",
        "<HW-CORE>",
        "[~HW-CORE]",
        "[admin@MK] > ",
        "FGT60E # ",
        "MA5800-X7(config)#",
        "ubnt@erx:~$ ",
        "Admin\\service#",
    ] {
        assert!(re.is_match(done), "{done:?}");
    }
    for banner in [
        "Welcome to router #1 > authorized use only\n",
        "#############################",
        "*** Acesso restrito #NOC ***\nCarregando",
        "Last login: Tue from 10.0.0.9 > ",
    ] {
        assert!(!re.is_match(banner), "{banner:?}");
    }
}

/// An OLT behind a banner full of `#`: login, an Enter that shows the
/// prompt, then each command answers after a pause with a line that
/// looks like a prompt (`Total: 3 #`) before the real one. The learned
/// prompt (`OLT-CENTRO#`) is what ends each command, not the first `#`.
#[test]
fn the_prompt_learned_at_login_ends_each_command() {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else { return };
        let read_line = |s: &mut std::net::TcpStream| -> Option<String> {
            let (mut line, mut b) = (Vec::new(), [0u8; 1]);
            loop {
                if !matches!(s.read(&mut b), Ok(1)) {
                    return None;
                }
                match b[0] {
                    b'\r' => return Some(String::from_utf8_lossy(&line).into()),
                    b'\n' => {}
                    c => line.push(c),
                }
            }
        };
        let _ = s.write_all(b"#######################\r\n# NOC #1 > acesso restrito #\r\n#######################\r\nUsername: ");
        if read_line(&mut s).is_none() {
            return;
        }
        let _ = s.write_all(b"Password: ");
        if read_line(&mut s).is_none() {
            return;
        }
        let _ = s.write_all(b"\r\nOLT-CENTRO#");
        while let Some(cmd) = read_line(&mut s) {
            let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
            if !cmd.is_empty() {
                let _ = s.write_all(b"Total: 3 #\r\n");
                std::thread::sleep(Duration::from_millis(400));
                let _ = s.write_all(format!("ok: {cmd}\r\n").as_bytes());
            }
            let _ = s.write_all(b"OLT-CENTRO#");
        }
    });
    with_env(|ctx, exec| {
        let out = net_connect(
            &json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                        "user": "admin", "password": "x-senha", "vendor": "generic",
                        "remember": false}),
            ctx,
            exec,
        )
        .unwrap();
        let id = out.split_whitespace().next().unwrap().to_string();
        assert!(out.contains("[session prompt: OLT-CENTRO#]"), "{out}");
        assert_eq!(
            terminal::learned_prompt(&id).as_deref(),
            Some("OLT-CENTRO#")
        );
        let res = terminal_batch(
            &json!({"id": id, "commands": ["show gpon onu", "show card"]}),
            ctx,
            exec,
        )
        .unwrap();
        let _ = terminal::close_terminal(&id);
        let sections: Vec<&str> = res.split("### ").skip(1).collect();
        assert_eq!(sections.len(), 2, "{res}");
        assert!(sections[0].contains("ok: show gpon onu"), "{res}");
        assert!(!sections[1].contains("ok: show gpon onu"), "{res}");
        assert!(sections[1].contains("ok: show card"), "{res}");
    });
}

/// A ZTE OLT that logs in to `ZXAN>`; `enable` asks `Password:` and
/// takes only `zxr10-teste`, then the prompt is `ZXAN#`. Records what
/// was typed.
fn fake_zte(typed: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> u16 {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else { return };
        let read_line = |s: &mut std::net::TcpStream| -> Option<String> {
            let (mut line, mut b) = (Vec::new(), [0u8; 1]);
            loop {
                if !matches!(s.read(&mut b), Ok(1)) {
                    return None;
                }
                match b[0] {
                    b'\r' => {
                        let l: String = String::from_utf8_lossy(&line).into();
                        typed.lock().unwrap().push(l.clone());
                        return Some(l);
                    }
                    b'\n' => {}
                    c => line.push(c),
                }
            }
        };
        let _ = s.write_all(b"Username:");
        let _ = read_line(&mut s);
        let _ = s.write_all(b"Password:");
        let _ = read_line(&mut s);
        let mut prompt = "ZXAN>";
        let _ = s.write_all(format!("\r\n{prompt}").as_bytes());
        while let Some(cmd) = read_line(&mut s) {
            let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
            if cmd == "enable" {
                let _ = s.write_all(b"Password:");
                let pw = read_line(&mut s).unwrap_or_default();
                if pw == "zxr10-teste" {
                    prompt = "ZXAN#";
                } else {
                    let _ = s.write_all(b"\r\n% Bad passwords\r\n");
                }
                let _ = s.write_all(format!("\r\n{prompt}").as_bytes());
                continue;
            }
            if !cmd.is_empty() {
                let _ = s.write_all(format!("ok: {cmd}\r\n").as_bytes());
            }
            let _ = s.write_all(prompt.as_bytes());
        }
    });
    port
}

#[test]
fn a_login_in_user_mode_runs_enable_with_the_vault_password() {
    let typed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let port = fake_zte(typed.clone());
    with_env(|ctx, exec| {
        let out = net_connect(
            &json!({"transport": "telnet", "host": "127.0.0.1", "port": port,
                        "user": "zte", "password": "login-pw", "vendor": "zte",
                        "enable_password": "zxr10-teste", "remember": false}),
            ctx,
            exec,
        )
        .unwrap();
        let id = out.split_whitespace().next().unwrap().to_string();
        assert!(out.contains("[session prompt: ZXAN>]"), "{out}");
        assert!(out.contains("[enable]"), "{out}");
        assert!(out.contains("ZXAN#"), "{out}");
        assert!(!out.contains("zxr10-teste"), "{out}");
        let res = terminal_batch(&json!({"id": id, "commands": ["show card"]}), ctx, exec).unwrap();
        let _ = terminal::close_terminal(&id);
        assert!(res.contains("ok: show card"), "{res}");
        let typed = typed.lock().unwrap().clone();
        let at = typed
            .iter()
            .position(|l| l == "enable")
            .expect("enable sent");
        assert_eq!(typed[at + 1], "zxr10-teste", "{typed:?}");
        assert!(
            typed.contains(&"terminal length 0".to_string()),
            "{typed:?}"
        );
    });
    // `enable` itself changes nothing; what comes after is judged alone.
    for c in ["enable", "en", "enable 15", "disable"] {
        assert_eq!(
            classify_network_command(Vendor::ZteOlt, c),
            NetCmdRisk::ReadOnly,
            "{c}"
        );
    }
    assert_eq!(
        classify_network_command(Vendor::HuaweiVrp, "super"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::CiscoIos, "enable secret x"),
        NetCmdRisk::Mutation
    );
    assert_eq!(
        classify_network_command(Vendor::MikrotikRouterOs, "enable"),
        NetCmdRisk::Mutation
    );
    assert!(in_user_mode(Vendor::CiscoIos, "R1>"));
    assert!(!in_user_mode(Vendor::CiscoIos, "R1#"));
    assert!(in_user_mode(Vendor::HuaweiVrp, "<HW>"));
    assert!(!in_user_mode(Vendor::HuaweiVrp, "[HW]"));
    assert!(!in_user_mode(Vendor::DatacomDmos, "DM4610>"));
}

#[test]
fn telnet_through_a_jump_host_and_changed_host_key() {
    let mut dev = DeviceEntry {
        host: "10.0.0.1".into(),
        user: "noc".into(),
        transport: DeviceTransport::Telnet,
        port: 23,
        ..Default::default()
    };
    assert_eq!(build_telnet_command(&dev).unwrap(), "telnet://10.0.0.1:23");
    dev.jump_host = Some("noc@bastiao.isp.net".into());
    dev.identity_file = Some(r"C:\Users\João Pedro\.ssh\id_ed25519".into());
    let t = build_telnet_command(&dev).unwrap();
    assert!(t.starts_with(TELNET_VIA_SSH), "{t}");
    assert!(t.ends_with(" -W 10.0.0.1:23 noc@bastiao.isp.net"), "{t}");
    assert!(t.contains("BatchMode=yes"), "{t}");
    assert!(
        t.contains(r#" -i "C:\Users\João Pedro\.ssh\id_ed25519" "#),
        "{t}"
    );
    dev.jump_host = Some("noc@192.0.2.9:9090".into());
    let t = build_telnet_command(&dev).unwrap();
    assert!(t.ends_with(" -p 9090 -W 10.0.0.1:23 noc@192.0.2.9"), "{t}");
    dev.jump_host = Some("noc@bastiao.isp.net".into());
    dev.identity_file = Some("-oProxyCommand=x".into());
    assert!(build_telnet_command(&dev).is_err());
    dev.identity_file = None;
    dev.jump_host = Some("-oProxyCommand=calc".into());
    assert!(build_telnet_command(&dev).is_err());

    let refused = "@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
                       Host key verification failed.";
    let note = host_key_changed_note(refused, "10.0.0.1", 22).unwrap();
    assert!(note.contains("`ssh-keygen -R 10.0.0.1`"), "{note}");
    assert!(note.contains("did not run it"), "{note}");
    let note = host_key_changed_note(refused, "10.0.0.1", 2222).unwrap();
    assert!(
        note.contains(r#"`ssh-keygen -R "[10.0.0.1]:2222"`"#),
        "{note}"
    );
    assert!(host_key_changed_note("Permission denied", "h", 22).is_none());

    let inv = parse_inventory(
            "[[devices]]\nname = \"olt-1\"\nhost = \"10.0.0.9\"\nvendor = \"zte_olt\"\nrole = \"olt\"\n\
             identity_file = \"~/.ssh/olt\"\nenable_secret_ref = \"net_olt_1_enable\"\n",
        )
        .unwrap();
    assert_eq!(
        inv[0].enable_secret_ref.as_deref(),
        Some("net_olt_1_enable")
    );
    assert_eq!(inv[0].role, DeviceRole::Olt);
}

#[test]
fn multi_client_inventory_disambiguates_same_device_name_and_auto_onboards_with_vpn() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("inventory.toml");

    let dev_a = DeviceEntry {
        name: "core-01".into(),
        client: Some("TelecomSul".into()),
        site: Some("DC-Curitiba".into()),
        vpn: Some("wg-telecomsul".into()),
        host: "10.0.0.1".into(),
        user: "admin".into(),
        vendor: Vendor::HuaweiVrp,
        role: DeviceRole::Core,
        ..Default::default()
    };
    let dev_b = DeviceEntry {
        name: "core-01".into(),
        client: Some("HospitalVida".into()),
        site: Some("Matriz-SP".into()),
        vpn: Some("wg-hospital".into()),
        host: "10.0.0.1".into(),
        user: "admin".into(),
        vendor: Vendor::MikrotikRouterOs,
        role: DeviceRole::Core,
        ..Default::default()
    };
    upsert_inventory_device(&inv_path, dev_a).unwrap();
    upsert_inventory_device(&inv_path, dev_b).unwrap();

    let loaded = load_inventory(dir.path(), Some(dir.path())).unwrap();
    assert_eq!(loaded.len(), 2);

    // Requesting `core-01` without client must refuse to guess and list both clients
    let err = find_inventory_device(&loaded, "core-01", None).unwrap_err();
    assert!(err.contains("TelecomSul/core-01"), "{err}");
    assert!(err.contains("HospitalVida/core-01"), "{err}");

    // Requesting with explicit client or qualified `Client/device` resolves unambiguously
    let hit_a = find_inventory_device(&loaded, "core-01", Some("TelecomSul")).unwrap();
    assert_eq!(hit_a.vendor, Vendor::HuaweiVrp);
    assert_eq!(hit_a.vpn.as_deref(), Some("wg-telecomsul"));

    let hit_b = find_inventory_device(&loaded, "HospitalVida/core-01", None).unwrap();
    assert_eq!(hit_b.vendor, Vendor::MikrotikRouterOs);
    assert_eq!(hit_b.vpn.as_deref(), Some("wg-hospital"));

    // WireGuard .conf parser & profile saver
    let wg_conf = r#"
[Interface]
PrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=
Address = 10.250.0.2/32

[Peer]
PublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=
AllowedIPs = 10.0.0.0/24, 172.16.50.0/24
Endpoint = vpn.telecomsul.com.br:51820
"#;
    let prof = save_wireguard_profile(dir.path(), "wg-telecomsul", wg_conf, dir.path()).unwrap();
    assert_eq!(prof.name, "wg-telecomsul");
    assert_eq!(prof.address.as_deref(), Some("10.250.0.2/32"));
    assert_eq!(prof.allowed_ips, vec!["10.0.0.0/24", "172.16.50.0/24"]);
    assert_eq!(
        prof.endpoint.as_deref(),
        Some("vpn.telecomsul.com.br:51820")
    );

    assert_eq!(
        derive_secret_ref_name(Some("Telecom Sul"), "core-01"),
        "net_telecom_sul_core_01"
    );
    assert!(remove_inventory_device(&inv_path, Some("TelecomSul"), "core-01").unwrap());
    let after_rem = load_inventory(dir.path(), Some(dir.path())).unwrap();
    assert_eq!(after_rem.len(), 1);
    assert_eq!(after_rem[0].client.as_deref(), Some("HospitalVida"));
}

#[test]
fn subnet_expansion_and_host_fingerprinting_for_proxmox_mikrotik_and_huawei() {
    let cidr = expand_subnet_or_range("10.0.0.0/30", 16);
    assert_eq!(cidr, vec!["10.0.0.1", "10.0.0.2"]);
    let range = expand_subnet_or_range("192.168.10.5-7", 16);
    assert_eq!(range, vec!["192.168.10.5", "192.168.10.6", "192.168.10.7"]);

    // Proxmox VE host (ports 22 + 8006)
    let pve_rows = vec![
        ProbeRow {
            host: "10.0.0.10".into(),
            resolved_ip: "10.0.0.10".into(),
            port: 22,
            service: "SSH",
            open: true,
            rtt_ms: Some(1.2),
            detail: "SSH-2.0-OpenSSH_9.2p1 Debian".into(),
        },
        ProbeRow {
            host: "10.0.0.10".into(),
            resolved_ip: "10.0.0.10".into(),
            port: 8006,
            service: "Proxmox-VE",
            open: true,
            rtt_ms: Some(1.5),
            detail: "conectado".into(),
        },
    ];
    let (vendor, role, transport, port, tags) = fingerprint_probed_host(&pve_rows).unwrap();
    assert_eq!(vendor, Vendor::Proxmox);
    assert_eq!(role, DeviceRole::Server);
    assert_eq!(transport, DeviceTransport::Ssh);
    assert_eq!(port, 22);
    assert!(tags.contains(&"proxmox".to_string()));

    // MikroTik RouterOS (Winbox 8291)
    let mk_rows = vec![ProbeRow {
        host: "10.0.0.1".into(),
        resolved_ip: "10.0.0.1".into(),
        port: 8291,
        service: "Winbox",
        open: true,
        rtt_ms: Some(0.9),
        detail: "conectado".into(),
    }];
    let (mk_vendor, mk_role, _, _, _) = fingerprint_probed_host(&mk_rows).unwrap();
    assert_eq!(mk_vendor, Vendor::MikrotikRouterOs);
    assert_eq!(mk_role, DeviceRole::Border);
}

#[test]
fn scp_transfer_builder_and_rtt_jitter_stats_work() {
    let dev = DeviceEntry {
        name: "pve-01".into(),
        client: Some("TelecomSul".into()),
        host: "10.50.0.10".into(),
        port: 2222,
        user: "root".into(),
        jump_host: Some("bastion@203.0.113.5".into()),
        legacy_ssh: true,
        ..Default::default()
    };
    let local = Path::new("/tmp/dump.pcap");
    let up = build_scp_args(&dev, "upload", local, "/var/tmp/dump.pcap").unwrap();
    assert!(up.contains(&"-P".to_string()));
    assert!(up.contains(&"2222".to_string()));
    assert!(up.contains(&"-J".to_string()));
    assert!(up.contains(&"bastion@203.0.113.5".to_string()));
    assert_eq!(up.last().unwrap(), "root@10.50.0.10:/var/tmp/dump.pcap");

    let down = build_scp_args(&dev, "download", local, "/etc/pve/storage.cfg").unwrap();
    assert_eq!(down[down.len() - 2], "root@10.50.0.10:/etc/pve/storage.cfg");
    assert_eq!(down.last().unwrap(), "/tmp/dump.pcap");
    assert!(build_scp_args(&dev, "invalid", local, "/tmp/x").is_err());

    let stats = compute_rtt_jitter_stats(4, &[10.0, 14.0, 12.0]);
    assert_eq!(stats.sent, 4);
    assert_eq!(stats.received, 3);
    assert!((stats.loss_pct - 25.0).abs() < 0.01);
    assert!((stats.min_ms - 10.0).abs() < 0.01);
    assert!((stats.max_ms - 14.0).abs() < 0.01);
    assert!((stats.avg_ms - 12.0).abs() < 0.01);
    assert!((stats.jitter_ms - 3.0).abs() < 0.01);
}

#[test]
fn net_diff_and_net_transfer_enforce_read_and_write_policy() {
    let scratch =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let ws = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
    let outside = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
    let outside_cfg = outside.path().join("outside.cfg");
    std::fs::write(&outside_cfg, "hostname OUTSIDE\n").unwrap();
    std::fs::write(ws.path().join("a.cfg"), "hostname A\n").unwrap();
    std::fs::write(ws.path().join("b.cfg"), "hostname B\n").unwrap();
    std::fs::write(ws.path().join(".env"), "SECRET=123\n").unwrap();

    let mut policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Default,
        ws.path(),
    );
    policy.rules =
        vec![
            zerith_security::Rule::parse(zerith_security::RuleKind::Deny, "read_file(*.env)")
                .unwrap(),
        ];

    let ctx = CallCtx {
        workspace: ws.path(),
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(5),
        timeout: Duration::from_secs(5),
        host: &host,
    };

    // In-workspace files and inline configs work.
    let ok = net_diff(&json!({"before": "a.cfg", "after": "b.cfg"}), &ctx, &exec).unwrap();
    assert!(ok.contains("hostname B"), "{ok}");
    let inline = net_diff(
            &json!({"before": "hostname A\ninterface Gi0/1\n ip address 1.1.1.1 255.255.255.0", "after": "hostname B\ninterface Gi0/1\n ip address 1.1.1.1 255.255.255.0"}),
            &ctx,
            &exec,
        )
        .unwrap();
    assert!(inline.contains("hostname B"), "{inline}");

    // Outside-workspace and denied `.env` files are rejected before reading.
    assert!(matches!(
        net_diff(
            &json!({"before": outside_cfg.to_string_lossy(), "after": "b.cfg"}),
            &ctx,
            &exec
        ),
        Err(ToolError::Denied(_))
    ));
    assert!(matches!(
        net_diff(&json!({"before": ".env", "after": "b.cfg"}), &ctx, &exec),
        Err(ToolError::Denied(_))
    ));

    // net_transfer enforces write_file on download and read_file on upload.
    assert!(matches!(
        net_transfer(
            &json!({"direction": "download", "host": "10.0.0.1", "local_path": "out.bin", "remote_path": "/tmp/a"}),
            &ctx,
            &exec
        ),
        Err(ToolError::Denied(_))
    ));
    assert!(matches!(
        net_transfer(
            &json!({"direction": "upload", "host": "10.0.0.1", "local_path": outside_cfg.to_string_lossy(), "remote_path": "/tmp/a"}),
            &ctx,
            &exec
        ),
        Err(ToolError::Denied(_))
    ));
    assert!(matches!(
        net_transfer(
            &json!({"direction": "upload", "host": "10.0.0.1", "local_path": ".env", "remote_path": "/tmp/a"}),
            &ctx,
            &exec
        ),
        Err(ToolError::Denied(_))
    ));
}

#[test]
fn emit_terminal_progress_formats_ok_and_err_lines_to_live_sink() {
    use std::sync::{Arc, Mutex};

    let host = crate::Host::default();
    let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let captured_cb = Arc::clone(&captured);
    host.sink().set_live(Some(Arc::new(move |ev| {
        if let crate::HostEvent::ToolProgress { tool, chunk } = ev {
            captured_cb.lock().unwrap().push((tool, chunk));
        }
    })));

    let cancel = zerith_providers::Cancel::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(5),
        timeout: Duration::from_secs(5),
        host: &host,
    };

    let snap_dev = terminal::TerminalSnapshot {
        id: "term-1".into(),
        command: "ssh admin@10.0.0.1".into(),
        vendor: Some("mikrotik_router_os".into()),
        device: Some("core-01".into()),
        host: Some("10.0.0.1".into()),
        role: Some("core".into()),
        client: Some("TelecomSul".into()),
        vpn: None,
        transport: Some("ssh".into()),
        alive: true,
        busy: false,
        idle_secs: 0,
    };
    let snap_host_only = terminal::TerminalSnapshot {
        id: "term-2".into(),
        command: "ssh admin@10.0.0.2".into(),
        vendor: None,
        device: None,
        host: Some("edge-02".into()),
        role: None,
        client: None,
        vpn: None,
        transport: None,
        alive: true,
        busy: false,
        idle_secs: 0,
    };

    emit_terminal_progress(
        &exec,
        "net_broadcast",
        &snap_dev,
        142,
        &Ok::<(), ToolError>(()),
    );
    emit_terminal_progress(
        &exec,
        "net_backup",
        &snap_host_only,
        500,
        &Err::<(), ToolError>(ToolError::Failed("timeout".into())),
    );
    host.sink().set_live(None);

    let lines = captured.lock().unwrap().clone();
    assert_eq!(
        lines,
        vec![
            (
                "net_broadcast".to_string(),
                "[ok] core-01 (142ms)\n".to_string()
            ),
            (
                "net_backup".to_string(),
                "[erro] edge-02: timeout\n".to_string()
            ),
        ]
    );
}

#[test]
fn net_path_parses_linux_english_and_windows_ptbr_ping_outputs() {
    let linux_out = "\
PING 10.0.0.1 (10.0.0.1) 56(84) bytes of data.
64 bytes from 10.0.0.1: icmp_seq=1 ttl=64 time=10.0 ms
64 bytes from 10.0.0.1: icmp_seq=2 ttl=64 time=14.0 ms
64 bytes from 10.0.0.1: icmp_seq=3 ttl=64 time=12.0 ms

--- 10.0.0.1 ping statistics ---
4 packets transmitted, 3 received, 25% packet loss, time 3005ms
rtt min/avg/max/mdev = 10.000/12.000/14.000/1.632 ms
";
    let s1 = parse_ping_output(linux_out, 4).expect("linux stats");
    assert_eq!(s1.sent, 4);
    assert_eq!(s1.received, 3);
    assert!((s1.loss_pct - 25.0).abs() < 0.01);
    assert!((s1.min_ms - 10.0).abs() < 0.01);
    assert!((s1.avg_ms - 12.0).abs() < 0.01);
    assert!((s1.max_ms - 14.0).abs() < 0.01);
    assert!((s1.jitter_ms - 3.0).abs() < 0.01);

    let win_ptbr = "\
Disparando 10.0.0.1 com 32 bytes de dados:
Resposta de 10.0.0.1: bytes=32 tempo=8ms TTL=64
Resposta de 10.0.0.1: bytes=32 tempo<1ms TTL=64
Resposta de 10.0.0.1: bytes=32 tempo=12ms TTL=64
Resposta de 10.0.0.1: bytes=32 tempo=10ms TTL=64

Estatísticas do Ping para 10.0.0.1:
    Pacotes: Enviados = 4, Recebidos = 4, Perdidos = 0 (0% de perda),
Aproximar um número redondo de vezes em milissegundos:
    Mínimo = 0ms, Máximo = 12ms, Média = 7ms
";
    let s2 = parse_ping_output(win_ptbr, 4).expect("pt-br stats");
    assert_eq!(s2.sent, 4);
    assert_eq!(s2.received, 4);
    assert!((s2.loss_pct - 0.0).abs() < 0.01);
    assert!((s2.min_ms - 0.0).abs() < 0.01);
    assert!((s2.max_ms - 12.0).abs() < 0.01);
    assert!((s2.avg_ms - 7.0).abs() < 0.01);

    let win_en = "\
Packets: Sent = 4, Received = 2, Lost = 2 (50% loss),
Approximate round trip times in milli-seconds:
    Minimum = 20ms, Maximum = 30ms, Average = 25ms
";
    let s3 = parse_ping_output(win_en, 4).expect("win-en stats");
    assert_eq!(s3.sent, 4);
    assert_eq!(s3.received, 2);
    assert!((s3.loss_pct - 50.0).abs() < 0.01);
    assert!((s3.min_ms - 20.0).abs() < 0.01);
    assert!((s3.max_ms - 30.0).abs() < 0.01);
    assert!((s3.avg_ms - 25.0).abs() < 0.01);
}

#[test]
fn mtu_binary_search_finds_exact_boundary() {
    assert_eq!(
        binary_search_mtu(|mtu| Ok(mtu <= 1500)).unwrap(),
        Some(1500)
    );
    assert_eq!(
        binary_search_mtu(|mtu| Ok(mtu <= 1492)).unwrap(),
        Some(1492)
    );
    assert_eq!(
        binary_search_mtu(|mtu| Ok(mtu <= 1420)).unwrap(),
        Some(1420)
    );
    assert_eq!(
        binary_search_mtu(|mtu| Ok(mtu <= 1387)).unwrap(),
        Some(1387)
    );
    assert_eq!(
        binary_search_mtu(|mtu| Ok(mtu <= 1280)).unwrap(),
        Some(1280)
    );
    assert_eq!(binary_search_mtu(|_| Ok(false)).unwrap(), None);
}

#[test]
fn net_diff_preserves_acl_order_and_emits_vendor_rollbacks_and_redacts_kv() {
    // 1. Reordered ACL lines MUST produce a diff instead of empty no-op
    let acl_before = "\
ip access-list extended EDGE-IN
 10 permit tcp any any eq 443
 20 deny ip any any
";
    let acl_after = "\
ip access-list extended EDGE-IN
 20 deny ip any any
 10 permit tcp any any eq 443
";
    let acl_diff =
        compute_hierarchical_net_diff(acl_before, acl_after, Some(Vendor::CiscoIos), false);
    assert!(
        acl_diff.contains("bloco (ordenado): ip access-list extended EDGE-IN"),
        "{acl_diff}"
    );
    assert!(
        acl_diff.contains("- 10 permit tcp any any eq 443"),
        "{acl_diff}"
    );
    assert!(
        acl_diff.contains("+ 10 permit tcp any any eq 443"),
        "{acl_diff}"
    );

    // 2. Junos rollback uses `delete` / `set`
    let junos_before = "\
interfaces {
    ge-0/0/0 {
        unit 0 {
            family inet {
                address 10.0.0.1/30;
            }
        }
    }
}
";
    let junos_after = "\
interfaces {
    ge-0/0/0 {
        unit 0 {
            family inet {
                address 10.0.0.1/30;
                address 10.0.0.2/30;
            }
        }
    }
}
";
    let j_diff = compute_hierarchical_net_diff(junos_before, junos_after, None, false);
    assert!(j_diff.contains("vendor: juniper_junos"), "{j_diff}");
    assert!(
        j_diff.contains("delete interfaces ge-0/0/0 unit 0 family inet address 10.0.0.2/30"),
        "{j_diff}"
    );

    // 3. FortiOS rollback uses `unset` / `delete`
    let forti_before = "\
config system interface
    edit port1
        set ip 10.0.0.1 255.255.255.0
    next
end
";
    let forti_after = "\
config system interface
    edit port1
        set ip 10.0.0.1 255.255.255.0
        set allowaccess ping https
    next
end
";
    let f_diff = compute_hierarchical_net_diff(forti_before, forti_after, None, false);
    assert!(f_diff.contains("vendor: fortinet_forti_os"), "{f_diff}");
    assert!(f_diff.contains("unset allowaccess"), "{f_diff}");
    assert!(!f_diff.contains("no set "), "{f_diff}");

    // 4. MikroTik RouterOS rollback uses `/section remove [find ...]` and NEVER `no add` / `no set`
    let ros_before = "\
/ip firewall filter
add chain=input action=accept protocol=icmp comment=\"allow-ping\"
";
    let ros_after = "\
/ip firewall filter
add chain=input action=accept protocol=icmp comment=\"allow-ping\"
add chain=forward action=drop comment=\"drop-all\"
";
    let r_diff = compute_hierarchical_net_diff(ros_before, ros_after, None, false);
    assert!(r_diff.contains("vendor: mikrotik_router_os"), "{r_diff}");
    assert!(
        r_diff.contains("/ip firewall filter remove [find comment=\"drop-all\"]"),
        "{r_diff}"
    );
    assert!(!r_diff.contains("no add"), "{r_diff}");
    assert!(!r_diff.contains("no set"), "{r_diff}");

    // 5. Key=value and quoted secret redaction
    assert_eq!(
        sanitize_config_line_on_demand(
            "add name=peer1 password=SuperSecret123 secret=\"My Secret\""
        ),
        "add name=peer1 password=<REDACTED> secret=\"<REDACTED>\""
    );
    assert_eq!(
        sanitize_config_line_on_demand("set psksecret ENC abcdef123456"),
        "set psksecret ENC <REDACTED>"
    );
    assert_eq!(
        sanitize_config_line_on_demand("set community=private-ro pre-shared-key MyPSK"),
        "set community=<REDACTED> pre-shared-key <REDACTED>"
    );
}

#[test]
fn net_probe_does_not_infer_vendor_from_ports_830_or_8443_alone() {
    let row_830 = vec![ProbeRow {
        host: "10.0.0.5".into(),
        resolved_ip: "10.0.0.5".into(),
        port: 830,
        service: port_service_label(830),
        open: true,
        rtt_ms: Some(1.0),
        detail: "conectado".into(),
    }];
    assert_eq!(port_service_label(830), "NETCONF/SSH");
    let (v_830, ..) = fingerprint_probed_host(&row_830).unwrap();
    assert_eq!(v_830, Vendor::Generic);

    let row_8443 = vec![ProbeRow {
        host: "10.0.0.6".into(),
        resolved_ip: "10.0.0.6".into(),
        port: 8443,
        service: port_service_label(8443),
        open: true,
        rtt_ms: Some(1.0),
        detail: "conectado".into(),
    }];
    assert_eq!(port_service_label(8443), "HTTPS");
    let (v_8443, ..) = fingerprint_probed_host(&row_8443).unwrap();
    assert_eq!(v_8443, Vendor::Generic);

    // With TLS Subject evidence it SHOULD detect FortiOS
    let row_8443_forti = vec![ProbeRow {
        host: "10.0.0.6".into(),
        resolved_ip: "10.0.0.6".into(),
        port: 8443,
        service: port_service_label(8443),
        open: true,
        rtt_ms: Some(1.0),
        detail: "TLS CN=FortiGate O=Fortinet".into(),
    }];
    let (v_forti, ..) = fingerprint_probed_host(&row_8443_forti).unwrap();
    assert_eq!(v_forti, Vendor::FortinetFortiOs);
}

#[test]
fn backup_validation_preserves_latest_and_writes_timestamped_history() {
    let dir = tempfile::tempdir().unwrap();
    let bdir = dir.path().join("backups/client/core-01");
    let (latest, hist1, _) =
        write_validated_backup(&bdir, "hostname CORE-01\n!\n", Some(Vendor::CiscoIos)).unwrap();
    assert!(latest.exists());
    assert!(hist1.exists());
    assert_ne!(latest, hist1);

    // Failed / empty / CLI-error / timeout outputs must fail validation and never touch latest.cfg
    assert!(validate_backup_output("").is_err());
    assert!(validate_backup_output("% Invalid input detected at '^' marker.").is_err());
    assert!(validate_backup_output("[tempo esgotado esperando prompt]").is_err());
    assert_eq!(
        std::fs::read_to_string(&latest).unwrap(),
        "hostname CORE-01\n!\n"
    );
}

/// The Globenet core switch was replaced (MikroTik CRS309 -> Nexus 5000)
/// keeping name and IP: the banner says so, and the model is told.
#[test]
fn a_banner_of_another_vendor_marks_a_replaced_device() {
    let dev = DeviceEntry {
        name: "swcore".into(),
        client: Some("globenet".into()),
        host: "10.77.76.2".into(),
        vendor: Vendor::MikrotikRouterOs,
        ..Default::default()
    };
    let (v, note) = swapped_device(
        &dev,
        "Nexus 5000 Switch
(admin@10.77.76.2) Password:",
    )
    .unwrap();
    assert_eq!(v, Vendor::CiscoNxos);
    assert!(
        note.contains("replaced") && note.contains("ask the user"),
        "{note}"
    );
    // Same vendor, a family the banner cannot split, or no product name.
    assert!(swapped_device(&dev, "MikroTik RouterOS 6.49").is_none());
    let ios = DeviceEntry {
        vendor: Vendor::CiscoIosXe,
        ..dev.clone()
    };
    assert!(swapped_device(&ios, "User Access Verification").is_none());
    let generic = DeviceEntry {
        vendor: Vendor::Generic,
        ..dev
    };
    assert!(swapped_device(&generic, "Nexus 5000 Switch").is_none());
}

/// Live check against a real old switch, run by hand only:
/// `ZERITH_HOME=<isolated home with the device> ZB_LIVE_DEVICE=client/name
/// cargo test -p zerith-tools live_old_switch -- --ignored --nocapture`.
/// No password is sent: it stops at the device's password prompt.
#[test]
#[ignore]
fn live_old_switch_reconnects_with_legacy_ssh() {
    let target = std::env::var("ZB_LIVE_DEVICE").expect("ZB_LIVE_DEVICE=client/name");
    let (client, name) = target.split_once('/').unwrap();
    let ws = std::env::current_dir().unwrap();
    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        &ws,
    );
    let ctx = CallCtx {
        workspace: &ws,
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(40),
        timeout: Duration::from_secs(40),
        host: &host,
    };
    let res = net_connect(
        &json!({"device": name, "client": client, "auto_vpn": false,
                    "timeout_secs": 12, "remember": false}),
        &ctx,
        &exec,
    )
    .unwrap();
    println!("{res}");
    if let Some(id) = res.split_whitespace().find(|w| w.starts_with("term-")) {
        // `ZB_LIVE_CMD`: one read-only command, typed as the model would.
        if let Ok(cmd) = std::env::var("ZB_LIVE_CMD") {
            let out = terminal_batch(&json!({"id": id, "commands": [cmd]}), &ctx, &exec);
            println!("{}", out.unwrap_or_else(|e| e.to_string()));
        }
        let _ = terminal::close_terminal(id);
    }
}

#[test]
fn an_old_device_offer_asks_for_legacy_ssh() {
    assert!(ssh_needs_legacy(
            "Unable to negotiate with 10.77.76.2 port 22: no matching host key type found. Their offer: ssh-rsa"
        ));
    assert!(ssh_needs_legacy(
        "no matching MAC found. Their offer: hmac-sha1"
    ));
    assert!(!ssh_needs_legacy("Permission denied, please try again."));
}

#[test]
fn legacy_ssh_and_scp_include_cbc_kex_identity_file_batch_and_legacy_flag() {
    let dev = DeviceEntry {
        name: "olt-01".into(),
        host: "10.0.0.8".into(),
        user: "admin".into(),
        identity_file: Some("/home/ops/.ssh/id_olt".into()),
        enable_secret_ref: Some("olt-enable".into()),
        legacy_ssh: true,
        ..Default::default()
    };
    let ssh = build_ssh_command(&dev).unwrap();
    assert!(ssh.contains("-i /home/ops/.ssh/id_olt"), "{ssh}");
    assert!(ssh.contains("diffie-hellman-group-exchange-sha1"), "{ssh}");
    assert!(ssh.contains("aes128-cbc,aes256-cbc,3des-cbc"), "{ssh}");

    let scp =
        build_scp_args_with(&dev, "download", Path::new("/tmp/x"), "/cfg", true, true).unwrap();
    assert!(scp.contains(&"-O".to_string()));
    assert!(scp.contains(&"BatchMode=yes".to_string()));
    assert!(scp.contains(&"-i".to_string()));
    assert!(scp.contains(&"/home/ops/.ssh/id_olt".to_string()));
    assert!(scp.iter().any(|a| a.contains("aes128-cbc")));
    assert!(scp
        .iter()
        .any(|a| a.contains("diffie-hellman-group-exchange-sha1")));
    assert_eq!(dev.enable_secret_ref.as_deref(), Some("olt-enable"));
}

#[test]
fn isp_noc_vendors_parse_serialize_paging_backup_risk_and_detection() {
    let cases = [
        (
            Vendor::HuaweiOlt,
            "huawei_olt",
            &["huawei_olt", "smartax", "ma5600t", "ma5800"][..],
            Some("scroll"),
            "display current-configuration",
        ),
        (
            Vendor::ZteOlt,
            "zte_olt",
            &["zte", "zte_olt", "zxa10", "c320", "c600"][..],
            Some("terminal length 0"),
            "show running-config",
        ),
        (
            Vendor::FiberHomeOlt,
            "fiberhome_olt",
            &["fiberhome", "fiberhome_olt", "an5516", "an6000"][..],
            Some("terminal length 0"),
            "show running-config",
        ),
        (
            Vendor::Datacom,
            "datacom",
            &["datacom", "dmos", "dmswitch"][..],
            Some("paginate false"),
            "show running-config",
        ),
        (
            Vendor::VyOS,
            "vyos",
            &["vyos", "vyatta"][..],
            Some("set terminal length 0"),
            "show configuration commands",
        ),
        (
            Vendor::AristaEos,
            "arista_eos",
            &["arista", "eos", "arista_eos"][..],
            Some("terminal length 0"),
            "show running-config",
        ),
        (
            Vendor::Proxmox,
            "proxmox",
            &["proxmox", "pve", "proxmox_ve"][..],
            Some("export SYSTEMCTL_PAGER=cat"),
            "pvesh get /nodes/$(hostname)/status",
        ),
    ];

    for (vendor, canon, aliases, paging, backup_cmd) in cases {
        assert_eq!(vendor.as_str(), canon);
        for a in aliases {
            assert_eq!(Vendor::parse(a), Some(vendor), "alias {a}");
        }
        assert_eq!(vendor.disable_paging_cmd(), paging, "{canon}");
        assert_eq!(
            default_backup_command_for_vendor(Some(canon)),
            backup_cmd,
            "{canon}"
        );
        // Round-trip serde matches canonical `as_str()`
        let json_val = serde_json::to_string(&vendor).unwrap();
        assert_eq!(json_val, format!("\"{canon}\""), "{canon}");
        let back: Vendor = serde_json::from_str(&json_val).unwrap();
        assert_eq!(back, vendor);
    }

    // Risk classification per vendor
    assert_eq!(
        classify_network_command(Vendor::HuaweiOlt, "scroll"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::HuaweiOlt, "display ont info 0 all"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::HuaweiOlt, "board reset 0/1"),
        NetCmdRisk::Dangerous
    );
    assert_eq!(
        classify_network_command(Vendor::Datacom, "paginate false"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::VyOS, "set terminal length 0"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(
            Vendor::VyOS,
            "set interfaces ethernet eth0 address 10.0.0.1/24"
        ),
        NetCmdRisk::Mutation
    );
    assert_eq!(
        classify_network_command(Vendor::Proxmox, "qm list"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::Proxmox, "pct config 101"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::Proxmox, "pvesh get /nodes/pve01/status"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::Proxmox, "qm stop 101"),
        NetCmdRisk::Mutation
    );
    assert_eq!(
        classify_network_command(Vendor::Proxmox, "qm destroy 101"),
        NetCmdRisk::Dangerous
    );
    assert_eq!(
        classify_network_command(Vendor::Proxmox, "pct destroy 101"),
        NetCmdRisk::Dangerous
    );

    // Config detection + vendor rollback negation
    assert_eq!(
        detect_config_vendor("sysname OLT-01\nont-lineprofile gpon profile-id 1", ""),
        Vendor::HuaweiOlt
    );
    assert_eq!(
        detect_config_vendor("interface gpon-olt_1/2/1\n  onu 1 type ZTE-F660", ""),
        Vendor::ZteOlt
    );
    assert_eq!(
        detect_config_vendor("AN5516-04\nset whitelist phy_addr add ...", ""),
        Vendor::FiberHomeOlt
    );
    assert_eq!(
        detect_config_vendor("DmOS 5.2\ndot1q vlan 100", ""),
        Vendor::Datacom
    );
    assert_eq!(
        detect_config_vendor("set interfaces ethernet eth0 description WAN", ""),
        Vendor::VyOS
    );
    assert_eq!(
        detect_config_vendor("! Arista DCS-7050SX\ninterface Ethernet1", ""),
        Vendor::AristaEos
    );
    assert_eq!(
        negate_cli_command(Vendor::HuaweiOlt, "ont add 0 1 sn-auth 4857"),
        "undo ont add 0 1 sn-auth 4857"
    );
    assert_eq!(
        negate_cli_command(Vendor::VyOS, "set protocols bgp 65001 neighbor 10.0.0.2"),
        "delete protocols bgp 65001 neighbor 10.0.0.2"
    );

    // Prepare commands for VyOS & Proxmox
    assert_eq!(
        prepare_network_command(Vendor::VyOS, "ping 10.0.0.1")
            .unwrap()
            .0,
        "ping 10.0.0.1 count 4"
    );
    assert_eq!(
        prepare_network_command(Vendor::Proxmox, "ping 10.0.0.1")
            .unwrap()
            .0,
        "ping -c 4 10.0.0.1"
    );

    // Banner fingerprinting for new vendors
    let row = |banner: &str| {
        vec![ProbeRow {
            host: "10.0.0.50".into(),
            resolved_ip: "10.0.0.50".into(),
            port: 22,
            service: "SSH",
            open: true,
            rtt_ms: Some(1.0),
            detail: banner.into(),
        }]
    };
    assert_eq!(
        fingerprint_probed_host(&row("SmartAX MA5800-X7"))
            .unwrap()
            .0,
        Vendor::HuaweiOlt
    );
    assert_eq!(
        fingerprint_probed_host(&row("ZXA10 C320")).unwrap().0,
        Vendor::ZteOlt
    );
    assert_eq!(
        fingerprint_probed_host(&row("FiberHome AN6000")).unwrap().0,
        Vendor::FiberHomeOlt
    );
    assert_eq!(
        fingerprint_probed_host(&row("Datacom DmOS SSH")).unwrap().0,
        Vendor::Datacom
    );
    assert_eq!(
        fingerprint_probed_host(&row("VyOS 1.4")).unwrap().0,
        Vendor::VyOS
    );
    assert_eq!(
        fingerprint_probed_host(&row("Arista EOS")).unwrap().0,
        Vendor::AristaEos
    );

    // CLI error detection for OLT/Datacom/shell
    assert!(has_cli_error("% Unknown command, the error locates at '^'").is_some());
    assert!(has_cli_error("% Parameter error").is_some());
    assert!(has_cli_error("bash: pvesh: command not found").is_some());
    // Refusals that are not syntax errors, one per vendor family.
    for refused in [
        "failure: already have such address",
        "Failure: SN already exists",
        "% Failed to commit one or more configuration items",
        "error: commit failed: (statements constraint check failed)",
        "Aborted: 'interface gigabit-ethernet 1/1/1': invalid",
        "Command authorization failed.",
        "%Error 20206: Invalid ONU",
    ] {
        assert!(
            has_cli_error(&format!("cmd\n{refused}\n")).is_some(),
            "{refused}"
        );
    }
    // The same words inside a description are not an error.
    assert!(has_cli_error(" description \"link failure: backup\"").is_none());
}

#[test]
fn master_vendors_parse_serialize_paging_risk_and_detection() {
    let cases = [
        (
            Vendor::CiscoIosXe,
            "cisco_iosxe",
            &[
                "cisco_iosxe",
                "ios_xe",
                "iosxe",
                "asr1001",
                "asr1001x",
                "asr1000",
            ][..],
            Some("terminal length 0"),
            "show running-config",
        ),
        (
            Vendor::DatacomDmos,
            "datacom_dmos",
            &[
                "datacom_dmos",
                "dm4050",
                "dm4170",
                "dm4360",
                "dm4370",
                "dm4610",
            ][..],
            Some("paginate false"),
            "show running-config",
        ),
        (
            Vendor::DatacomDmswitch,
            "datacom_dmswitch",
            &["datacom_dmswitch", "dm2104", "dm3000", "dm4000", "dm4100"][..],
            Some("paginate false"),
            "show running-config",
        ),
        (
            Vendor::ParksOlt,
            "parks_olt",
            &["parks", "parks_olt", "fiberlink"][..],
            Some("terminal length 0"),
            "show running-config",
        ),
        (
            Vendor::UbiquitiAirOs,
            "ubiquiti_airos",
            &["ubiquiti_airos", "airos", "airmax_ac", "ltu", "ubnt"][..],
            None,
            "cat /tmp/system.cfg",
        ),
        (
            Vendor::UbiquitiUnifi,
            "ubiquiti_unifi",
            &["ubiquiti_unifi", "unifi", "uisp"][..],
            None,
            "mca-cli-op info && cat /tmp/system.cfg",
        ),
    ];

    for (vendor, canon, aliases, paging, backup_cmd) in cases {
        assert_eq!(vendor.as_str(), canon);
        for a in aliases {
            assert_eq!(Vendor::parse(a), Some(vendor), "alias {a}");
        }
        assert_eq!(vendor.disable_paging_cmd(), paging, "{canon}");
        assert_eq!(
            default_backup_command_for_vendor(Some(canon)),
            backup_cmd,
            "{canon}"
        );
        let json_val = serde_json::to_string(&vendor).unwrap();
        assert_eq!(json_val, format!("\"{canon}\""), "{canon}");
        let back: Vendor = serde_json::from_str(&json_val).unwrap();
        assert_eq!(back, vendor);
    }

    assert_eq!(
        classify_network_command(
            Vendor::CiscoIosXe,
            "show platform hardware qfp active datapath utilization"
        ),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::DatacomDmos, "show erps"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::DatacomDmswitch, "paginate false"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::UbiquitiAirOs, "mca-status"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::UbiquitiAirOs, "wstalist"),
        NetCmdRisk::ReadOnly
    );
    assert_eq!(
        classify_network_command(Vendor::UbiquitiAirOs, "reboot"),
        NetCmdRisk::Dangerous
    );
    assert_eq!(
        prepare_network_command(Vendor::UbiquitiAirOs, "ping 10.0.0.1")
            .unwrap()
            .0,
        "ping -c 4 10.0.0.1"
    );
}

/// The tunnel that routes an IP is the one with the most specific route;
/// host and broadcast rows are not networks.
#[test]
fn system_tunnels_parse_and_the_most_specific_route_wins() {
    let raw = "DESK-SVC|198.18.10.2|198.18.10.255/32,198.18.10.2/32,198.18.10.0/24\n\
                   NETLAB|10.200.200.3|172.18.0.0/16,10.200.200.0/24,172.31.0.0/16,100.64.0.0/13,224.0.0.0/4\n\
                   |\n";
    let t = parse_system_tunnels(raw);
    assert_eq!(t.len(), 2);
    assert_eq!(t[0].routes, ["198.18.10.0/24"]);
    assert_eq!(t[1].address.as_deref(), Some("10.200.200.3"));
    assert!(!t[1].routes.iter().any(|r| r.starts_with("224.")));
    assert_eq!(
        tunnel_for(&t, "198.18.10.1"),
        Some(("DESK-SVC".into(), "198.18.10.0/24".into()))
    );
    assert_eq!(
        tunnel_for(&t, "100.70.1.2").map(|x| x.0).as_deref(),
        Some("NETLAB")
    );
    // Not routed by any tunnel: the default route takes it.
    assert_eq!(tunnel_for(&t, "172.25.254.1"), None);
    assert_eq!(tunnel_for(&t, "não-é-ip"), None);
}

#[test]
fn net_change_builds_vendor_tx_plans_evaluates_checks_and_respects_dry_run() {
    let xe = build_tx_plan(
        Vendor::CiscoIosXe,
        vec!["show ip bgp summary".into()],
        vec!["interface Lo99".into(), "description test".into()],
        vec!["show ip bgp summary".into()],
        vec![],
        180,
        TxMode::Native,
    );
    assert_eq!(xe.rollback_mode, "iosxe_revert_timer");
    assert_eq!(xe.apply_sequence[0], "configure terminal revert timer 3");
    assert_eq!(xe.confirm_sequence, vec!["configure confirm"]);
    assert_eq!(xe.rollback_sequence, vec!["configure revert now"]);
    assert_eq!(xe.commit_step, None);

    // Junos: a failure before `commit confirmed` must discard the
    // candidate, never `rollback 1` (the previous, legitimate commit).
    let junos = build_tx_plan(
        Vendor::JuniperJunos,
        vec![],
        vec!["set interfaces lo0 description x".into()],
        vec![],
        vec![],
        180,
        TxMode::Native,
    );
    let at = junos.commit_step.unwrap();
    assert!(junos.apply_sequence[at].starts_with("commit confirmed"));
    assert_eq!(junos.abandon_sequence[0], "rollback 0");
    assert!(junos.rollback_sequence.contains(&"rollback 1".into()));

    let dmos = build_tx_plan(
        Vendor::DatacomDmos,
        vec![],
        vec!["dot1q vlan 100".into()],
        vec![],
        vec![],
        120,
        TxMode::Native,
    );
    assert_eq!(dmos.rollback_mode, "dmos_commit_confirmed");
    assert!(dmos.apply_sequence.contains(&"commit confirmed 2".into()));
    assert_eq!(dmos.confirm_sequence, vec!["config", "commit", "exit"]);
    assert_eq!(dmos.rollback_sequence, vec!["commit abort"]);

    // MikroTik has no native rollback here: without rollback_commands the
    // plan reverts nothing, and net_change refuses it before applying.
    let mt = build_tx_plan(
        Vendor::MikrotikRouterOs,
        vec![],
        vec!["/ip address add address=10.9.9.1/24 interface=ether2".into()],
        vec![],
        vec![],
        120,
        TxMode::Explicit,
    );
    assert!(mt.rollback_sequence.is_empty());
    let ws = std::env::current_dir().unwrap();
    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        &ws,
    );
    let ctx = CallCtx {
        workspace: &ws,
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(5),
        timeout: Duration::from_secs(5),
        host: &host,
    };
    let change = json!({
        "id": "term-none",
        "vendor": "mikrotik",
        "config_commands": ["/ip address add address=10.9.9.1/24 interface=ether2"],
    });
    let err = net_change(&change, &ctx, &exec).unwrap_err();
    assert!(err.to_string().contains("rollback_commands"), "{err}");
    let mut dry = change.clone();
    dry["dry_run"] = json!(true);
    let plan = net_change(&dry, &ctx, &exec).unwrap();
    assert!(plan.contains("rollback_commands"), "{plan}");

    assert!(evaluate_post_checks(
        &[("show bgp".into(), "192.0.2.1 Estab 120".into())],
        &["Estab".into()],
        &["Idle".into()],
    )
    .is_ok());

    let errs = evaluate_post_checks(
        &[("show bgp".into(), "192.0.2.1 Idle 0".into())],
        &["Estab".into()],
        &["Idle".into()],
    )
    .unwrap_err();
    assert_eq!(errs.len(), 2);

    // A dead ping fails even when the chosen pattern sits in its header.
    let dead = "PING 10.20.10.1 56(84) bytes of data.\n\n3 packets transmitted, 0 received, 100% packet loss";
    let errs = evaluate_post_checks(
        &[("ping 10.20.10.1 count 3".into(), dead.into())],
        &["10.20.10.1".into()],
        &[],
    )
    .unwrap_err();
    assert!(errs.iter().any(|e| e.contains("100% de perda")), "{errs:?}");
    assert!(ping_got_nothing(
        "ping 1.1.1.1",
        "Success rate is 0 percent (0/5)"
    ));
    assert!(!ping_got_nothing(
        "ping 1.1.1.1",
        "3 packets transmitted, 3 received, 0% packet loss"
    ));
    assert!(!ping_got_nothing("show log", "100% packet loss"));

    // A refused command is remembered per session, whitespace aside.
    assert_eq!(refused_before("term-refused", "show ip arp"), None);
    remember_refused("term-refused", "show  ip arp", "comando inválido");
    assert_eq!(
        refused_before("term-refused", "show ip arp"),
        Some("comando inválido")
    );
    assert_eq!(refused_before("term-other", "show ip arp"), None);
    // It was accepted since: the note is gone.
    forget_refused("term-refused", "show ip arp");
    assert_eq!(refused_before("term-refused", "show ip arp"), None);
    // A session with no known vendor keeps its own memory.
    assert_eq!(refused_scope("term-refused"), "session:term-refused");
    // What survives a restart: vendor scopes only, with their labels.
    let mut m: HashMap<String, HashMap<String, &'static str>> = HashMap::new();
    m.entry("vendor:cisco_iosxe".into())
        .or_default()
        .insert("show ip arp".into(), "comando inválido");
    m.entry("session:term-9".into())
        .or_default()
        .insert("x".into(), "erro de sintaxe");
    let vendors: HashMap<&String, &HashMap<String, &'static str>> =
        m.iter().filter(|(s, _)| s.starts_with("vendor:")).collect();
    let text = serde_json::to_string(&vendors).unwrap();
    assert!(!text.contains("session:"), "{text}");
    let back: HashMap<String, HashMap<String, String>> = serde_json::from_str(&text).unwrap();
    assert_eq!(
        refused_label(&back["vendor:cisco_iosxe"]["show ip arp"]),
        "comando inválido"
    );
    assert_eq!(refused_label("texto estranho"), "recusado antes");

    let pol = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Default,
        Path::new("."),
    );
    let ctx = CallCtx {
        workspace: Path::new("."),
        policy: &pol,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(5),
        timeout: Duration::from_secs(5),
        host: &host,
    };
    let out = net_change(
        &json!({
            "vendor": "cisco_iosxe",
            "config_commands": ["interface Lo0", "description noc"],
            "revert_timer_secs": 120,
            "dry_run": true
        }),
        &ctx,
        &exec,
    )
    .unwrap();
    assert!(out.contains("\"status\": \"dry_run\""), "{out}");
    assert!(out.contains("configure terminal revert timer 2"), "{out}");

    let action = net_change_action(
        &json!({
            "id": "term-1",
            "config_commands": ["interface Lo0"]
        }),
        &ctx,
    )
    .unwrap();
    assert!(action.is_some());
}

#[test]
fn client_profile_round_trips_and_preserved_across_device_edits() {
    let dir = tempfile::tempdir().unwrap();
    let inv_path = dir.path().join("inventory.toml");
    upsert_client_profile(
        &inv_path,
        ClientProfile {
            name: "AcmeNet".into(),
            user: Some("noc".into()),
            secret_ref: Some("net_client_acmenet".into()),
            jump_host: Some("198.18.0.1".into()),
            vpn: Some("wg-acme".into()),
            snmp_community_ref: None,
        },
    )
    .unwrap();
    upsert_inventory_device(
        &inv_path,
        DeviceEntry {
            name: "bng-01".into(),
            client: Some("AcmeNet".into()),
            host: "10.0.0.1".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let clients = load_client_profiles(dir.path(), Some(dir.path())).unwrap();
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].user.as_deref(), Some("noc"));
    assert_eq!(clients[0].jump_host.as_deref(), Some("198.18.0.1"));
}

#[test]
fn load_inventory_inherits_client_defaults_without_overwriting_device_fields() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("inventory.toml"),
        r#"
[[clients]]
name = "TelecomSul"
user = "noc"
jump_host = "198.18.1.1"
vpn = "wg-sul"
secret_ref = "net_client_telecomsul"

[[devices]]
name = "olt-01"
client = "telecomsul"
host = "10.10.0.2"

[[devices]]
name = "core-01"
client = "TelecomSul"
host = "10.10.0.1"
user = "admin-core"
jump_host = "198.18.2.2"
"#,
    )
    .unwrap();

    let devs = load_inventory(dir.path(), Some(dir.path())).unwrap();
    assert_eq!(devs.len(), 2);
    assert_eq!(devs[0].user, "noc");
    assert_eq!(devs[0].jump_host.as_deref(), Some("198.18.1.1"));
    assert_eq!(devs[0].vpn.as_deref(), Some("wg-sul"));
    assert_eq!(devs[1].user, "admin-core");
    assert_eq!(devs[1].jump_host.as_deref(), Some("198.18.2.2"));
    assert_eq!(devs[1].vpn.as_deref(), Some("wg-sul"));
}

#[test]
fn public_ip_classification_and_smart_vpn_gating() {
    // Public IPv4 & IPv6
    assert!(host_is_public_ip("1.2.3.253"));
    assert!(host_is_public_ip("admin@1.2.3.253:9090"));
    assert!(host_is_public_ip("8.8.8.8"));
    assert!(host_is_public_ip("1.2.6.6:22"));
    assert!(host_is_public_ip("[2804:4ad8::1]:22"));
    assert!(host_is_public_ip("2804:4ad8::1"));

    // Non-public IPv4 & IPv6 (RFC1918, CGNAT, RFC 2544 benchmarking 198.18.0.0/15, link-local, loopback, ULA)
    assert!(!host_is_public_ip("10.50.40.1"));
    assert!(!host_is_public_ip("172.25.254.1"));
    assert!(!host_is_public_ip("192.168.88.1"));
    assert!(!host_is_public_ip("100.64.0.10:9090"));
    assert!(!host_is_public_ip("netops@198.18.10.1"));
    assert!(!host_is_public_ip("169.254.10.1"));
    assert!(!host_is_public_ip("127.0.0.1"));
    assert!(!host_is_public_ip("fc00::1"));
    assert!(!host_is_public_ip("fe80::1"));
    assert!(!host_is_public_ip("ne20.globenet.local"));

    let vpn_private_only = WireGuardProfile {
        name: "wg-globenet".into(),
        path: std::path::PathBuf::from("wg-globenet.conf"),
        address: Some("10.99.0.2/32".into()),
        allowed_ips: vec!["10.0.0.0/8".into(), "0.0.0.0/0".into()],
        endpoint: None,
    };
    let vpn_specific_public = WireGuardProfile {
        name: "wg-acl".into(),
        path: std::path::PathBuf::from("wg-acl.conf"),
        address: Some("10.99.0.2/32".into()),
        allowed_ips: vec!["1.2.3.253/32".into()],
        endpoint: None,
    };

    let dev_pub = DeviceEntry {
        name: "ne20".into(),
        host: "1.2.3.253".into(),
        port: 9090,
        vpn: Some("wg-globenet".into()),
        ..Default::default()
    };
    let (needs, note) = endpoint_needs_vpn(&dev_pub, std::slice::from_ref(&vpn_private_only), &[]);
    assert!(
        !needs,
        "public IP should bypass generic/0.0.0.0/0 WireGuard"
    );
    assert!(note.unwrap_or_default().contains("IP público"));

    let dev_pub_policy = DeviceEntry {
        vpn: Some("wg-acl".into()),
        ..dev_pub.clone()
    };
    let (needs_specific, _) = endpoint_needs_vpn(&dev_pub_policy, &[vpn_specific_public], &[]);
    assert!(needs_specific, "specific /32 AllowedIPs should engage VPN");

    let dev_priv = DeviceEntry {
        name: "concentrador".into(),
        host: "10.50.40.1".into(),
        vpn: Some("wg-globenet".into()),
        ..Default::default()
    };
    let (needs_priv, _) = endpoint_needs_vpn(&dev_priv, &[vpn_private_only], &[]);
    assert!(needs_priv);
}

#[test]
fn apply_client_defaults_skips_vpn_and_jump_for_public_ips_only() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("inventory.toml"),
        r#"
[[clients]]
name = "Globenet"
user = "netops"
jump_host = "198.18.10.1"
vpn = "wg-globenet"

[[devices]]
name = "ne20"
client = "Globenet"
host = "1.2.3.253"
port = 9090

[[devices]]
name = "concentrador"
client = "Globenet"
host = "10.50.40.1"
port = 9090
"#,
    )
    .unwrap();

    let devs = load_inventory(dir.path(), Some(dir.path())).unwrap();
    assert_eq!(devs.len(), 2);
    // Public border router keeps default user, does NOT inherit private jump/VPN
    assert_eq!(devs[0].user, "netops");
    assert_eq!(devs[0].jump_host, None);
    assert_eq!(devs[0].vpn, None);
    // Private router inherits both user and client jump/VPN
    assert_eq!(devs[1].user, "netops");
    assert_eq!(devs[1].jump_host.as_deref(), Some("198.18.10.1"));
    assert_eq!(devs[1].vpn.as_deref(), Some("wg-globenet"));
}

#[test]
fn reach_note_for_public_ip_never_suggests_wireguard_or_jump() {
    let dev = DeviceEntry {
        name: "ne20".into(),
        host: "1.2.3.253".into(),
        port: 9090,
        ..Default::default()
    };
    let note = reach_note(&dev).unwrap_or_default();
    assert!(note.contains("IP público"), "{note}");
    assert!(note.contains("9090"), "{note}");
    assert!(!note.contains("jump_host"), "{note}");
}

#[test]
fn resolve_connect_device_ignores_zero_ports_and_respects_host_and_legacy_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join(".zerith")).unwrap();
    std::fs::write(
        ws.join(".zerith/inventory.toml"),
        r#"
[[devices]]
name = "test-ne20-globenet"
client = "TestGlobenet"
host = "10.50.40.1"
port = 9090
user = "netops"
vendor = "huawei_vrp"
jump_host = "198.18.10.1"
vpn = "wg-globenet"
"#,
    )
    .unwrap();

    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        ws,
    );
    let ctx = CallCtx {
        workspace: ws,
        policy: &policy,
        memory: None,
        scope: None,
    };

    // Strict schema placeholder port=0, baud_rate=0 must keep configured port 9090
    let r1 = resolve_connect_target(
        &json!({
            "device": "test-ne20-globenet",
            "client": "TestGlobenet",
            "port": 0,
            "baud_rate": 0,
            "legacy_ssh": true
        }),
        &ctx,
    )
    .unwrap();
    assert_eq!(r1.dev.host, "10.50.40.1");
    assert_eq!(r1.dev.port, 9090);
    assert_eq!(r1.dev.baud_rate, 9600);
    assert!(r1.dev.legacy_ssh);
    assert!(!r1.explicit_endpoint_override);

    // Passing a public IP host override switches host AND clears old private jump/VPN
    let r2 = resolve_connect_target(
        &json!({
            "device": "test-ne20-globenet",
            "client": "TestGlobenet",
            "host": "1.2.3.253",
            "port": 0
        }),
        &ctx,
    )
    .unwrap();
    assert_eq!(r2.dev.host, "1.2.3.253");
    assert_eq!(r2.dev.port, 9090);
    assert_eq!(r2.dev.jump_host, None);
    assert_eq!(r2.dev.vpn, None);
    assert!(r2.explicit_endpoint_override);
}

#[test]
fn fallback_access_round_trips_parses_deduplicates_and_preserves_primary_on_upsert() {
    let ep =
        parse_access_endpoint_str("telnet://noc@10.43.43.2:23 via joao@198.18.10.1 # out-of-band")
            .expect("should parse endpoint string");
    assert_eq!(ep.host, "10.43.43.2");
    assert_eq!(ep.port, Some(23));
    assert_eq!(ep.transport, Some(DeviceTransport::Telnet));
    assert_eq!(ep.user.as_deref(), Some("noc"));
    assert_eq!(ep.jump_host.as_deref(), Some("joao@198.18.10.1"));
    assert_eq!(ep.label.as_deref(), Some("out-of-band"));

    let mut dev = DeviceEntry {
        name: "ne20".into(),
        client: Some("Globenet".into()),
        host: "10.50.40.254".into(),
        port: 9090,
        user: "netops".into(),
        vpn: Some("wg-globenet".into()),
        jump_host: Some("198.18.10.1".into()),
        ..Default::default()
    };
    let ep_pub = parse_access_endpoint_str("1.2.3.253:9090 # wan-publica").unwrap();
    assert!(dev.add_fallback_endpoint(ep_pub.clone()));
    // Duplicate is ignored
    assert!(!dev.add_fallback_endpoint(ep_pub));
    // Primary duplicate is ignored
    assert!(!dev.add_fallback_endpoint(
        parse_access_endpoint_str("10.50.40.254:9090 via 198.18.10.1").unwrap()
    ));

    let candidates = dev.access_candidates();
    assert_eq!(candidates.len(), 2);
    assert!(candidates[0].0.is_none());
    assert_eq!(candidates[0].1.host, "10.50.40.254");
    assert!(candidates[1].0.is_some());
    assert_eq!(candidates[1].1.host, "1.2.3.253");
    // Public fallback must NOT inherit private primary's WireGuard/jump_host
    assert_eq!(candidates[1].1.vpn, None);
    assert_eq!(candidates[1].1.jump_host, None);

    // TOML round-trip + workspace net_inventory upsert with add_fallback and host change
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        ws,
    );
    let ctx = CallCtx {
        workspace: ws,
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host_rt = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(5),
        timeout: Duration::from_secs(5),
        host: &host_rt,
    };

    net_inventory(
        &json!({
            "action": "upsert",
            "scope": "workspace",
            "name": "ne20-test",
            "client": "Globenet",
            "host": "10.50.40.254",
            "port": 9090,
            "user": "netops",
            "vendor": "huawei_vrp",
            "add_fallback": "1.2.3.253:9090 # ip-publico"
        }),
        &ctx,
        &exec,
    )
    .unwrap();

    // Updating primary host keeps the previous IP automatically as fallback too
    net_inventory(
        &json!({
            "action": "upsert",
            "scope": "workspace",
            "name": "ne20-test",
            "client": "Globenet",
            "host": "1.2.3.254",
            "port": 0
        }),
        &ctx,
        &exec,
    )
    .unwrap();

    let inv = load_inventory(ws, None).unwrap();
    let saved = inv.iter().find(|d| d.name == "ne20-test").unwrap();
    assert_eq!(saved.host, "1.2.3.254");
    assert_eq!(saved.port, 9090);
    assert_eq!(saved.vendor, Vendor::HuaweiVrp);
    assert_eq!(saved.fallback_access.len(), 2);
    let listed = net_inventory(
        &json!({"action": "list", "query": "1.2.3.253"}),
        &ctx,
        &exec,
    )
    .unwrap_or_default();
    assert!(listed.contains("ne20-test"), "{listed}");
    assert!(listed.contains("fallbacks="), "{listed}");
}

#[test]
fn infer_vendor_from_metadata_identifies_brands_and_net_inventory_applies_it() {
    assert_eq!(
        infer_vendor_from_metadata("borda-mk", "admin", Some("CCR1036 RouterOS"), &[]),
        Some(Vendor::MikrotikRouterOs)
    );
    assert_eq!(
        infer_vendor_from_metadata("ne20-core", "noc", None, &[]),
        Some(Vendor::HuaweiVrp)
    );
    assert_eq!(
        infer_vendor_from_metadata("olt-centro", "admin", Some("Huawei MA5800 OLT"), &[]),
        Some(Vendor::HuaweiOlt)
    );
    assert_eq!(
        infer_vendor_from_metadata("swcore", "admin", Some("Cisco Nexus 5000"), &[]),
        Some(Vendor::CiscoNxos)
    );
    assert_eq!(
        infer_vendor_from_metadata("bng-asr1001", "noc", Some("Cisco IOS-XE"), &[]),
        Some(Vendor::CiscoIosXe)
    );
    assert_eq!(
        infer_vendor_from_metadata("ap-torre", "ubnt", Some("AP Ubiquiti Nova Tribuna"), &[]),
        Some(Vendor::UbiquitiAirOs)
    );
    assert_eq!(
        infer_vendor_from_metadata("uap-ac", "admin", Some("Ubiquiti UniFi AP"), &[]),
        Some(Vendor::UbiquitiUnifi)
    );
    assert_eq!(
        infer_vendor_from_metadata("pve-acme", "root", None, &[]),
        Some(Vendor::Proxmox)
    );
    assert_eq!(
        infer_vendor_from_metadata("fw-matriz", "admin", Some("FortiGate 60F"), &[]),
        Some(Vendor::FortinetFortiOs)
    );
    assert_eq!(
        infer_vendor_from_metadata("pe-01", "noc", Some("Juniper JunOS MX204"), &[]),
        Some(Vendor::JuniperJunos)
    );
    assert_eq!(
        infer_vendor_from_metadata("equipamento-x", "admin", Some("benchmark interno"), &[]),
        None
    );

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let policy = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        ws,
    );
    let ctx = CallCtx {
        workspace: ws,
        policy: &policy,
        memory: None,
        scope: None,
    };
    let cancel = zerith_providers::Cancel::default();
    let host_rt = crate::Host::default();
    let exec = Exec {
        cancel: &cancel,
        deadline: std::time::Instant::now() + Duration::from_secs(5),
        timeout: Duration::from_secs(5),
        host: &host_rt,
    };

    // Omitting `vendor` automatically infers HuaweiVrp for an NE20 device
    net_inventory(
        &json!({
            "action": "upsert",
            "scope": "workspace",
            "name": "huawei-ne20-borda",
            "client": "Globenet",
            "host": "1.2.3.253",
            "port": 9090,
            "user": "netops"
        }),
        &ctx,
        &exec,
    )
    .unwrap();
    let inv = load_inventory(ws, None).unwrap();
    assert_eq!(inv[0].vendor, Vendor::HuaweiVrp);
}

#[test]
fn transfer_sizes_read_like_a_person_writes_them() {
    assert_eq!(human_bytes(0), "0 B");
    assert_eq!(human_bytes(1023), "1023 B");
    assert_eq!(human_bytes(1536), "1,5 KB");
    assert_eq!(human_bytes(5 * 1024 * 1024), "5,0 MB");
}

/// A copy that fails or runs out of time says where it stopped: a download
/// how much reached the disk, an upload its size and the rate it needed.
#[test]
fn a_stopped_transfer_reports_its_phase_and_progress() {
    let dir = tempfile::tempdir().unwrap();
    let got = dir.path().join("backup.rsc");
    std::fs::write(&got, vec![0u8; 2048]).unwrap();
    let mut down = TransferMeter::new(got.clone(), true);
    down.phase("scp");
    let s = down.status();
    assert!(s.contains("parou na fase `scp`"), "{s}");
    assert!(s.contains("2,0 KB recebidos"), "{s}");

    let file = dir.path().join("firmware.npk");
    std::fs::write(&file, vec![0u8; 1024 * 1024]).unwrap();
    let mut up = TransferMeter::new(file, false);
    up.phase("vpn");
    up.phase("scp");
    let s = up.status();
    assert!(s.contains("enviando 1,0 MB"), "{s}");
    assert!(s.contains("precisaria de mais de"), "{s}");
    // A folder counts every file under it.
    let sub = dir.path().join("pasta");
    std::fs::create_dir_all(sub.join("a")).unwrap();
    std::fs::write(sub.join("a/x"), [0u8; 100]).unwrap();
    std::fs::write(sub.join("y"), [0u8; 50]).unwrap();
    let mut folder = TransferMeter::new(sub, true);
    folder.phase("scp");
    assert!(
        folder.status().contains("150 B recebidos"),
        "{}",
        folder.status()
    );
}

#[test]
fn jump_host_password_target_parsing_handles_user_port_and_ipv6() {
    assert_eq!(
        parse_jump_host_target("netops@198.51.100.10:9090"),
        (Some("netops".into()), "198.51.100.10".into(), Some(9090))
    );
    assert_eq!(
        parse_jump_host_target("198.18.251.1"),
        (None, "198.18.251.1".into(), None)
    );
    assert_eq!(
        parse_jump_host_target("noc@alfa-borda-jump"),
        (Some("noc".into()), "alfa-borda-jump".into(), None)
    );
    assert_eq!(
        parse_jump_host_target("noc@[2001:db8::1]:2222"),
        (Some("noc".into()), "2001:db8::1".into(), Some(2222))
    );
}

#[test]
fn jump_host_password_selection_handles_two_prompts_and_key_jump() {
    // 1. Distinct jump + target passwords across 2 prompts, stopping on a 3rd.
    let (mut uj, mut ut) = (false, false);
    assert_eq!(
        choose_password_for_prompt(
            "netops@198.51.100.10's password:",
            "192.0.2.11",
            Some("netops@198.51.100.10:9090"),
            Some("jump_pw"),
            Some("target_pw"),
            &mut uj,
            &mut ut,
        ),
        Some("jump_pw")
    );
    assert!(uj && !ut);
    assert_eq!(
        choose_password_for_prompt(
            "noc@192.0.2.11's password:",
            "192.0.2.11",
            Some("netops@198.51.100.10:9090"),
            Some("jump_pw"),
            Some("target_pw"),
            &mut uj,
            &mut ut,
        ),
        Some("target_pw")
    );
    assert!(uj && ut);
    assert_eq!(
        choose_password_for_prompt(
            "Password:",
            "192.0.2.11",
            Some("netops@198.51.100.10:9090"),
            Some("jump_pw"),
            Some("target_pw"),
            &mut uj,
            &mut ut,
        ),
        None
    );

    // 2. SSH-key jump host: first prompt already mentions target device.
    let (mut uj, mut ut) = (false, false);
    assert_eq!(
        choose_password_for_prompt(
            "cisco@192.0.2.11's password:",
            "192.0.2.11",
            Some("alfa-borda-jump"),
            Some("jump_pw"),
            Some("target_pw"),
            &mut uj,
            &mut ut,
        ),
        Some("target_pw")
    );
    assert!(!uj && ut);

    // 3. Shared password fallback when jump_pw is absent across generic prompts.
    let (mut uj, mut ut) = (false, false);
    assert_eq!(
        choose_password_for_prompt(
            "Password:",
            "192.0.2.11",
            Some("198.51.100.10"),
            None,
            Some("shared_pw"),
            &mut uj,
            &mut ut,
        ),
        Some("shared_pw")
    );
    assert_eq!(
        choose_password_for_prompt(
            "Password:",
            "192.0.2.11",
            Some("198.51.100.10"),
            None,
            Some("shared_pw"),
            &mut uj,
            &mut ut,
        ),
        Some("shared_pw")
    );

    // 4. Direct host (no jump_host) only answers once.
    let (mut uj, mut ut) = (false, false);
    assert_eq!(
        choose_password_for_prompt(
            "Password:",
            "192.0.2.11",
            None,
            Some("unused_jump"),
            Some("target_pw"),
            &mut uj,
            &mut ut,
        ),
        Some("target_pw")
    );
    assert_eq!(
        choose_password_for_prompt(
            "Password:",
            "192.0.2.11",
            None,
            Some("unused_jump"),
            Some("target_pw"),
            &mut uj,
            &mut ut,
        ),
        None
    );
}

#[test]
fn a_recursive_rm_is_dangerous_only_outside_scratch() {
    let risk = |c: &str| classify_network_command(Vendor::Linux, c);
    // The three waits measured on 21/12: cleanup under /tmp.
    for cmd in [
        "rm -rf /tmp/dnstest",
        "set -e; rm -rf /tmp/dnstest && mkdir -p /tmp/dnstest",
        "pkill -f x ; sleep 1; rm -rf /tmp/dnstest; systemctl start dnsmon-server",
        "rm -rf /tmp/snap.json /tmp/p.html /tmp/dnstest; ls /tmp | grep -i dnsmon",
    ] {
        assert_eq!(risk(cmd), NetCmdRisk::Mutation, "{cmd}");
    }
    for cmd in [
        "rm -rf /",
        "rm -rf /tmp/../etc",
        "rm -rf $X",
        "rm -fr /var/lib/dnsmon",
        "true & rm -rf /etc",
        "echo x | rm -rf /home",
        "for d in a b; do rm -rf $d; done",
        "rm -rf /tmp/x; /system reboot",
    ] {
        assert_eq!(risk(cmd), NetCmdRisk::Dangerous, "{cmd}");
    }
}
