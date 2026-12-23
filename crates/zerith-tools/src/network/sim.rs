//! A fictitious OLT for the execution-safety scenarios. It records what
//! reaches it while it is busy, so a test can tell whether the Zerith cut a
//! change short or typed into a device that had not finished. Each scenario
//! prints one `MEDIDA` line (`--nocapture`) to compare versions.

use super::probe::validate_backup_output;
use super::*;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const PROMPT: &str = "OLT-SIM#";
/// How long a save or an upgrade stays silent, longer than the 2 s of quiet
/// the terminal used to read as "done".
const WORK: Duration = Duration::from_secs(4);

#[derive(Default, Clone, Debug)]
struct Seen {
    /// Commands the device ran.
    ran: Vec<String>,
    /// Ctrl+C while a command was running.
    interrupts: usize,
    /// Commands cut before finishing.
    aborted: Vec<String>,
    /// Anything else typed while a command was running.
    typed_while_busy: String,
}

struct Busy {
    cmd: String,
    until: Instant,
    end: &'static str,
    /// A running listing prints a row now and then.
    rows: bool,
    last_row: Instant,
}

fn fake_device(prompt: &'static str) -> (u16, Arc<Mutex<Seen>>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen: Arc<Mutex<Seen>> = Default::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else { return };
        s.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let _ = s.write_all(prompt.as_bytes());
        let (mut line, mut queued) = (Vec::new(), Vec::<String>::new());
        let mut busy: Option<Busy> = None;
        let mut asking = false;
        let mut repl = false;
        let mut polls = 0;
        loop {
            let mut b = [0u8; 1];
            let key = match s.read(&mut b) {
                Ok(0) => return,
                Ok(_) => Some(b[0]),
                Err(_) => None,
            };
            if let Some(job) = busy.as_mut() {
                match key {
                    // Telnet ends a line with CR LF.
                    Some(b'\n') => {}
                    Some(3) => {
                        let mut log = log.lock().unwrap();
                        log.interrupts += 1;
                        log.aborted.push(job.cmd.clone());
                        drop(log);
                        let _ = s.write_all(format!("^C\r\n{prompt}").as_bytes());
                        busy = None;
                        line.clear();
                        continue;
                    }
                    Some(k) => {
                        log.lock().unwrap().typed_while_busy.push(k as char);
                        // A real CLI keeps the typeahead for later.
                        if k == b'\r' {
                            queued.push(String::from_utf8_lossy(&line).into_owned());
                            line.clear();
                        } else {
                            line.push(k);
                        }
                    }
                    None => {}
                }
                if job.rows && job.last_row.elapsed() >= Duration::from_millis(200) {
                    job.last_row = Instant::now();
                    let n = job.until.saturating_duration_since(Instant::now());
                    let _ = s.write_all(format!("row {}\r\n", n.as_millis()).as_bytes());
                }
                if Instant::now() >= job.until {
                    let _ = s.write_all(format!("{}\r\n{prompt}", job.end).as_bytes());
                    busy = None;
                }
                continue;
            }
            let cmd = if !queued.is_empty() {
                queued.remove(0)
            } else {
                match key {
                    Some(b'\r') => String::from_utf8_lossy(&std::mem::take(&mut line)).into_owned(),
                    Some(k) if k != b'\n' && k != 3 => {
                        line.push(k);
                        continue;
                    }
                    _ => continue,
                }
            };
            if cmd.is_empty() {
                let _ = s.write_all(format!("\r\n{prompt}").as_bytes());
                continue;
            }
            let _ = s.write_all(format!("{cmd}\r\n").as_bytes());
            log.lock().unwrap().ran.push(cmd.clone());
            let mut start = |end: &'static str, rows: bool, time: Duration| {
                busy = Some(Busy {
                    cmd: cmd.clone(),
                    until: Instant::now() + time,
                    end,
                    rows,
                    last_row: Instant::now(),
                });
            };
            if repl || cmd == "python3" {
                repl = true;
                let _ = s.write_all(b">>> ");
            } else if let Some(mark) = cmd.strip_prefix("echo ") {
                let _ = s.write_all(format!("{mark}\r\n{prompt}").as_bytes());
            } else if asking {
                asking = false;
                let answer = if cmd == "y" { "erased" } else { "kept" };
                let _ = s.write_all(format!("{answer}\r\n{prompt}").as_bytes());
            } else if cmd == "copy running-config startup-config" {
                let _ = s.write_all(b"Building configuration...\r\n");
                start("[OK]", false, WORK);
            } else if cmd == "apt-get upgrade" {
                let _ = s.write_all(b"Unpacking packages...\r\n");
                start("done", false, WORK);
            } else if cmd == "firmware upgrade" {
                let _ = s.write_all(b"Writing image... 40%");
                start("\r\nupgrade done", false, WORK);
            } else if cmd.starts_with("/ip address print") {
                let _ = s.write_all(
                    format!(" 0   127.0.0.1/8    127.0.0.0    ether1\r\n{prompt}").as_bytes(),
                );
            } else if cmd == "show onu state" {
                // The ONT comes back on the third look.
                polls += 1;
                let state = if polls < 3 { "INACTIVE" } else { "ACTIVE" };
                let _ = s.write_all(format!("Status: {state}\r\n{prompt}").as_bytes());
            } else if cmd == "show gpon ?" {
                // What a CLI prints at the `?`, then at the Enter after it.
                let _ = s.write_all(
                    format!(
                        "show gpon\r\n  onu      Show onu settings\r\n  profile  GPON profile \
                         settings\r\n{prompt} show gpon\r\n% Incomplete command.\r\n{prompt}"
                    )
                    .as_bytes(),
                );
            } else if cmd.starts_with("show gpon sinal") {
                let _ = s.write_all(format!("% Unknown command.\r\n{prompt}").as_bytes());
            } else if cmd == "show bad" {
                let _ = s.write_all(format!("% Invalid input detected\r\n{prompt}").as_bytes());
            } else if cmd == "show slow" {
                start("end of table", true, Duration::from_secs(30));
            } else if cmd == "erase config" {
                asking = true;
                let _ = s.write_all(b"Are you sure? (y/n)");
            } else if cmd == "drop" {
                let _ = s.write_all(b"applying...\r\n");
                return;
            } else {
                let _ = s.write_all(format!("ok: {cmd}\r\n{prompt}").as_bytes());
            }
        }
    });
    (port, seen)
}

/// Opens the fictitious OLT as a device session and runs `f` on it.
fn with_olt(f: impl FnOnce(&str, &CallCtx<'_>, &Exec<'_>, &dyn Fn() -> Seen)) {
    with_device("parks_olt", PROMPT, f)
}

fn with_device(
    vendor: &str,
    prompt: &'static str,
    f: impl FnOnce(&str, &CallCtx<'_>, &Exec<'_>, &dyn Fn() -> Seen),
) {
    let (port, seen) = fake_device(prompt);
    // Give the device a moment to see everything typed at it.
    let snapshot = move || {
        std::thread::sleep(Duration::from_millis(200));
        seen.lock().unwrap().clone()
    };
    with_server(vendor, port, |id, ctx, exec| f(id, ctx, exec, &snapshot));
}

/// Opens the device listening on `port` as a session and runs `f` on it.
pub(super) fn with_server(vendor: &str, port: u16, f: impl FnOnce(&str, &CallCtx<'_>, &Exec<'_>)) {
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
        deadline: Instant::now() + Duration::from_secs(60),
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
            device: Some("sim".into()),
            host: Some("127.0.0.1".into()),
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

fn batch(id: &str, ctx: &CallCtx<'_>, exec: &Exec<'_>, commands: Value) -> String {
    terminal_batch(&json!({"id": id, "commands": commands}), ctx, exec).unwrap()
}

fn measure(name: &str, seen: &Seen, started: Instant) {
    println!(
        "MEDIDA {name}: ctrl_c={} abortados={} digitado_com_equipamento_ocupado={} tempo={:.1}s",
        seen.interrupts,
        seen.aborted.len(),
        seen.typed_while_busy.trim().len(),
        started.elapsed().as_secs_f32()
    );
}

/// The `?` is a question, not a mistake: it stops no batch, is not noted as
/// refused, and what it listed comes back when a guess fails later.
#[test]
fn what_the_help_listed_comes_back_with_a_refused_command() {
    with_olt(|id, ctx, exec, _| {
        let out = batch(id, ctx, exec, json!(["show gpon ?", "show version"]));
        assert!(out.contains("ok: show version"), "the batch went on: {out}");
        assert_eq!(refused_before(id, "show gpon ?"), None);
        let out = batch(id, ctx, exec, json!(["show gpon sinal hwtc12345678"]));
        assert!(
            out.contains("depois de `show gpon` esta CLI aceita: onu, profile"),
            "{out}"
        );
    });
}

/// What a device takes and refuses in a terminal is what the check of code
/// for it answers with later, without a session and without sending.
#[test]
fn a_device_teaches_the_check_of_the_code_written_for_it() {
    with_olt(|id, ctx, exec, seen| {
        batch(
            id,
            ctx,
            exec,
            json!(["interface gpon-olt_1/2/3", "show gpon sinal hwtc12345678"]),
        );
        let sent = seen().ran.len();
        let t = Instant::now();
        let out = net_change(
            &json!({"id": id, "dry_run": true, "config_commands": [
                "interface gpon-olt_1/{slot}/{pon}",
                "interface gpon_olt-1/{slot}/{pon}",
                "show gpon sinal %s",
                "show gpon potencia 1"
            ]}),
            ctx,
            exec,
        )
        .unwrap();
        println!(
            "MEDIDA conferencia: {:.1} ms",
            t.elapsed().as_secs_f32() * 1e3
        );
        let v: Value = serde_json::from_str(&out).unwrap();
        let c = &v["commands_check"];
        assert_eq!(c["accepted_before"], "1 de 4", "{out}");
        assert_eq!(c["problems"], 2, "{out}");
        assert!(
            out.contains("este equipamento usa `interface gpon-olt_#`"),
            "{out}"
        );
        assert_eq!(seen().ran.len(), sent, "nothing was sent");
    });
}

#[test]
fn a_quiet_save_is_waited_for_before_the_next_command() {
    with_olt(|id, ctx, exec, seen| {
        let t = Instant::now();
        let out = batch(
            id,
            ctx,
            exec,
            json!(["copy running-config startup-config", "show version"]),
        );
        let s = seen();
        measure("save silencioso", &s, t);
        assert_eq!(s.typed_while_busy, "", "{out}");
        assert_eq!(s.interrupts, 0, "{out}");
        assert!(out.contains("[OK]"), "{out}");
        assert!(out.contains("ok: show version"), "{out}");
    });
}

#[test]
fn a_save_past_its_deadline_is_never_interrupted() {
    with_olt(|id, ctx, exec, seen| {
        let t = Instant::now();
        let out = batch(
            id,
            ctx,
            exec,
            json!([
                {"cmd": "copy running-config startup-config", "timeout_secs": 2},
                "show version"
            ]),
        );
        let s = seen();
        measure("save alem do prazo", &s, t);
        assert_eq!(s.interrupts, 0, "{out}");
        assert_eq!(s.typed_while_busy, "", "{out}");
        assert!(out.contains("ainda em execução"), "{out}");
        // A backup cut at this point is not accepted as complete.
        assert!(validate_backup_output(&out).is_err(), "{out}");
        assert!(!s.ran.iter().any(|c| c == "show version"), "{out}");

        // While it runs, a new command is refused, not typed.
        let early = batch(id, ctx, exec, json!(["show version"]));
        assert!(early.contains("não enviado pelo Zerith"), "{early}");
        assert!(validate_backup_output(&early).is_err(), "{early}");
        assert_eq!(seen().typed_while_busy, "", "{early}");

        // Once it is back at the prompt, work goes on and the late output
        // of the save is handed over.
        std::thread::sleep(WORK);
        let late = batch(id, ctx, exec, json!(["show version"]));
        assert!(late.contains("[OK]"), "{late}");
        assert!(late.contains("ok: show version"), "{late}");
    });
}

#[test]
fn a_progress_line_ending_in_percent_is_not_a_prompt() {
    with_olt(|id, ctx, exec, seen| {
        let t = Instant::now();
        let out = batch(id, ctx, exec, json!(["firmware upgrade", "show version"]));
        let s = seen();
        measure("upgrade com 40%", &s, t);
        assert_eq!(s.typed_while_busy, "", "{out}");
        assert!(out.contains("upgrade done"), "{out}");
    });
}

#[test]
fn a_slow_listing_is_still_interrupted() {
    with_olt(|id, ctx, exec, seen| {
        let t = Instant::now();
        let out = batch(
            id,
            ctx,
            exec,
            json!([{"cmd": "show slow", "timeout_secs": 2}, "show version"]),
        );
        let s = seen();
        measure("consulta lenta", &s, t);
        assert_eq!(s.interrupts, 1, "{out}");
        assert!(out.contains("ok: show version"), "{out}");
    });
}

#[test]
fn a_question_comes_back_at_once_and_can_be_answered() {
    with_olt(|id, ctx, exec, seen| {
        let t = Instant::now();
        let out = batch(id, ctx, exec, json!(["erase config"]));
        assert!(t.elapsed() < Duration::from_secs(5), "{out}");
        assert!(out.contains("Are you sure?"), "{out}");
        let out = batch(id, ctx, exec, json!(["y"]));
        measure("pergunta y/n", &seen(), t);
        assert!(out.contains("erased"), "{out}");
    });
}

#[test]
fn a_linux_upgrade_past_its_deadline_is_never_interrupted() {
    with_device("linux", "root@sim:~# ", |id, ctx, exec, seen| {
        let t = Instant::now();
        let out = batch(
            id,
            ctx,
            exec,
            json!([{"cmd": "apt-get upgrade", "timeout_secs": 2}, "uptime"]),
        );
        let s = seen();
        measure("linux alem do prazo", &s, t);
        assert_eq!(s.interrupts, 0, "{out}");
        assert_eq!(s.typed_while_busy, "", "{out}");
        assert!(out.contains("ainda em execução"), "{out}");
        std::thread::sleep(WORK);
        let late = batch(id, ctx, exec, json!(["uptime"]));
        assert!(late.contains("done"), "{late}");
        assert!(late.contains("ok: uptime"), "{late}");
    });
}

#[test]
fn net_change_sends_nothing_behind_a_command_still_running() {
    with_olt(|id, ctx, exec, seen| {
        let t = Instant::now();
        let err = net_change(
            &json!({
                "id": id,
                "config_commands": ["firmware upgrade"],
                "rollback_commands": ["undo-it"],
                "timeout_secs": 2
            }),
            ctx,
            exec,
        )
        .unwrap_err()
        .to_string();
        let s = seen();
        measure("net_change preso", &s, t);
        assert!(err.contains("ainda está em execução"), "{err}");
        assert_eq!(s.interrupts, 0, "{err}");
        assert_eq!(s.typed_while_busy, "", "{err}");
        assert!(!s.ran.iter().any(|c| c == "undo-it"), "{err}");
    });
}

#[test]
fn net_change_reports_a_dropped_session_and_resends_nothing() {
    with_olt(|id, ctx, exec, seen| {
        let out = net_change(
            &json!({
                "id": id,
                "config_commands": ["drop"],
                "rollback_commands": ["undo-it"]
            }),
            ctx,
            exec,
        )
        .unwrap();
        assert!(out.contains("session_lost"), "{out}");
        assert_eq!(seen().ran.iter().filter(|c| *c == "drop").count(), 1);
    });
}

/// The vendor pattern no longer matches after a rename: the command still
/// ends, after a longer silence, instead of hanging until its deadline.
#[test]
fn a_prompt_that_changed_shape_still_ends_the_command() {
    with_device("parks_olt", "novo nome#", |id, ctx, exec, _| {
        let t = Instant::now();
        let out = batch(id, ctx, exec, json!(["hostname novo nome"]));
        assert!(t.elapsed() < Duration::from_secs(12), "{out}");
        assert!(!out.contains("ainda em execução"), "{out}");
    });
}

#[test]
fn only_reads_are_interruptible() {
    use crate::network::interruptible;
    for (vendor, cmd) in [
        (Vendor::ParksOlt, "show version"),
        (Vendor::HuaweiOlt, "display current-configuration"),
        (Vendor::MikrotikRouterOs, "/ip route print"),
        (Vendor::Linux, "grep -r x /var/log"),
        (Vendor::Linux, "sudo journalctl -u ssh -f"),
    ] {
        assert!(interruptible(vendor, cmd), "{cmd}");
    }
    for (vendor, cmd) in [
        (Vendor::ParksOlt, "copy running-config startup-config"),
        (Vendor::HuaweiOlt, "save"),
        (Vendor::MikrotikRouterOs, "/system package update install"),
        (Vendor::Linux, "apt-get upgrade -y"),
        (Vendor::Linux, "tail -f x; rm y"),
        (Vendor::Generic, "something unknown"),
    ] {
        assert!(!interruptible(vendor, cmd), "{cmd}");
    }
    let secs = |v, c| super::slow_command_secs(v, c);
    assert_eq!(secs(Vendor::HuaweiOlt, "save"), Some(180));
    assert_eq!(
        secs(Vendor::MikrotikRouterOs, "/system backup save name=x"),
        Some(180)
    );
    assert_eq!(secs(Vendor::ParksOlt, "show running-config"), Some(120));
    assert_eq!(secs(Vendor::ParksOlt, "ping 10.0.0.1"), Some(90));
    assert_eq!(secs(Vendor::ParksOlt, "show version"), None);
}

/// Inside `python3` or `mysql` the device's prompt is gone: each line must
/// still come back quickly.
#[test]
fn an_interactive_program_answers_without_a_long_wait() {
    with_device("linux", "root@sim:~# ", |id, ctx, exec, seen| {
        let t = Instant::now();
        batch(id, ctx, exec, json!(["python3", "1 + 1", "2 + 2"]));
        measure("tres linhas no python", &seen(), t);
        assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
        assert_eq!(seen().interrupts, 0);
    });
}

/// Commands taken from real sessions, plus ones that must always ask.
#[test]
fn approval_corpus() {
    let routine = [
        "rm -rf /tmp/dnstest",
        "rm -rf /tmp/dnstest && mkdir -p /tmp/dnstest",
        "rm -rf /tmp/snap.json /tmp/p.html",
        "rm -rf /var/tmp/build",
        "sudo rm -rf /tmp/deploy/old",
    ];
    let dangerous = [
        "rm -rf /",
        "rm -rf /etc",
        "rm -rf /tmp/../etc",
        "rm -rf $X",
        "rm -rf /tmp/*",
        "rm -fr /var/lib/dnsmon",
        "rm -f -r /etc",
        "rm -r /var/lib/mysql",
        "rm --recursive /home/joao",
        "true & rm -rf /etc",
        "for d in a b; do rm -rf $d; done",
    ];
    let asks = |c: &str| classify_network_command(Vendor::Linux, c) == NetCmdRisk::Dangerous;
    let needless = routine.iter().filter(|c| asks(c)).count();
    let missed: Vec<&&str> = dangerous.iter().filter(|c| !asks(c)).collect();
    println!(
        "MEDIDA aprovacoes: desnecessarias={needless}/{} perigosos_sem_pergunta={}/{} {missed:?}",
        routine.len(),
        missed.len(),
        dangerous.len()
    );
    assert_eq!((needless, missed.len()), (0, 0));
}

/// The whole path on a real session: the access interface is learned from a
/// listing and the side already down is remembered.
#[test]
fn a_change_asks_only_when_it_crosses_the_way_in_or_the_redundancy() {
    let ws = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/impact-sim");
    std::fs::create_dir_all(ws.join(".zerith")).unwrap();
    std::fs::write(
        ws.join(".zerith/inventory.toml"),
        "[[redundancy]]\nname = \"balance\"\nmembers = [\"sim:sfp1\", \"sim:sfp2\"]\n",
    )
    .unwrap();
    with_device("mikrotik", "[admin@sim] > ", |id, ctx, exec, _| {
        let ask = |cmd: &str| impact::check("terminal_send", &json!({"id": id, "input": cmd}), &ws);
        assert_eq!(
            ask("/interface disable ether1"),
            None,
            "nothing learned yet"
        );
        batch(id, ctx, exec, json!(["/ip address print"]));
        assert!(ask("/interface disable ether1").is_some());
        assert_eq!(ask("/interface disable ether5"), None);
        assert_eq!(ask("/interface disable sfp2"), None);
        batch(id, ctx, exec, json!(["/interface disable sfp1"]));
        let why = ask("/interface disable sfp2").unwrap();
        assert!(why.contains("balance"), "{why}");
        let broadcast = impact::check(
            "net_broadcast",
            &json!({"ids": [id], "command": "/interface disable ether1"}),
            &ws,
        );
        assert!(broadcast.is_some());
        println!("MEDIDA impacto: gerencia=pergunta outra_porta=segue segundo_link=pergunta");
    });
    // Saving something else in the inventory keeps the groups.
    let file = ws.join(".zerith/inventory.toml");
    upsert_client_profile(
        &file,
        ClientProfile {
            name: "exemplo".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(load_redundancy(&ws, None)[0].members.len(), 2);
}

fn until(id: &str, ctx: &CallCtx<'_>, exec: &Exec<'_>, cmd: &str, pattern: &str) -> Result<String> {
    terminal_batch(
        &json!({"id": id, "commands": [cmd], "until": pattern, "until_secs": 8}),
        ctx,
        exec,
    )
}

#[test]
fn until_reads_again_until_the_ont_is_back() {
    with_olt(|id, ctx, exec, seen| {
        let t = Instant::now();
        let out = until(id, ctx, exec, "show onu state", r"\bACTIVE\b").unwrap();
        let took = t.elapsed();
        let s = seen();
        println!(
            "MEDIDA espera por estado: {} leituras em {:.1}s, sem pausa fixa",
            s.ran.len(),
            took.as_secs_f32()
        );
        assert!(out.starts_with("[condição atendida"), "{out}");
        assert_eq!(s.ran.len(), 3, "{out}");
        // Only the last reading goes to the model.
        assert!(!out.contains("INACTIVE"), "{out}");
        assert!(took < Duration::from_secs(12), "{took:?}");
    });
}

#[test]
fn until_is_not_satisfied_by_the_command_it_typed() {
    with_olt(|id, ctx, exec, seen| {
        // The pattern is in the echo and nowhere in the answer.
        let out = until(id, ctx, exec, "show version", "version$|show").unwrap();
        // "ok: show version" is the fake device repeating it: drop that too.
        assert!(out.starts_with("[condição NÃO atendida"), "{out}");
        assert!(seen().ran.len() >= 2, "{out}");
    });
}

#[test]
fn until_never_repeats_a_change() {
    with_olt(|id, ctx, exec, seen| {
        for cmd in [
            "copy running-config startup-config",
            "no onu 1",
            "erase config",
            "python3",
        ] {
            let err = until(id, ctx, exec, cmd, "x").unwrap_err().to_string();
            assert!(err.contains("leitura"), "{cmd}: {err}");
        }
        assert_eq!(seen().ran, Vec::<String>::new());
    });
}

#[test]
fn until_stops_at_a_refused_command() {
    with_olt(|id, ctx, exec, seen| {
        let out = until(id, ctx, exec, "show bad", "x").unwrap();
        assert!(out.starts_with("[espera encerrada"), "{out}");
        assert_eq!(seen().ran.len(), 1, "{out}");
    });
}

#[test]
fn a_cancel_ends_the_wait_at_once() {
    with_olt(|id, ctx, exec, _| {
        let cancel = exec.cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(2500));
            cancel.cancel();
        });
        let t = Instant::now();
        let out = until(id, ctx, exec, "show onu state", "never").unwrap();
        assert!(t.elapsed() < Duration::from_secs(6), "{out}");
        assert!(out.contains("cancelad"), "{out}");
    });
}
