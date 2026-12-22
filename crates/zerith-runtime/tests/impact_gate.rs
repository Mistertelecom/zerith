//! In Bypass mode, a change on the session's own way in still asks, and other
//! changes do not; a saved routine goes through the same gate. Its own binary:
//! it points ZERITH_HOME at a scratch folder.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use zerith_providers::{Cancel, Client, Protocol, ProviderConfig, ProviderKind, RetryPolicy};
use zerith_runtime::{
    approval_channel, run_agent_turn, AgentOptions, Approval, RunEvent, TurnContext,
};
use zerith_security::{preset, Mode, Policy};
use zerith_sessions::{SessionSource, Store};
use zerith_tools::Registry;

/// Serves `responses` in order, one per connection.
struct Fake {
    url: String,
}

fn serve(responses: Vec<String>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for resp in responses {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut r = BufReader::new(sock.try_clone().unwrap());
            let mut first = String::new();
            r.read_line(&mut first).unwrap();
            let mut len = 0;
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            let _ = sock.write_all(resp.as_bytes());
        }
    });
    Fake { url }
}

fn sse(chunks: &[Value]) -> String {
    let mut s = String::from(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    for c in chunks {
        s.push_str(&format!("data: {c}\n\n"));
    }
    s.push_str("data: [DONE]\n\n");
    s
}

fn text(t: &str) -> String {
    sse(&[
        json!({"choices":[{"delta":{"content":t}}]}),
        json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}),
    ])
}

fn calls(list: &[(&str, &str, Value)]) -> String {
    let frags: Vec<Value> = list
        .iter()
        .enumerate()
        .map(|(i, (id, name, args))| {
            json!({"index": i, "id": id, "function": {"name": name, "arguments": args.to_string()}})
        })
        .collect();
    sse(&[json!({"choices":[{"delta":{"tool_calls": frags}}]})])
}

fn client(url: &str, protocol: Protocol) -> Client {
    let mut cfg = ProviderConfig::new(ProviderKind::Custom).with_key("k");
    cfg.base_url = url.into();
    cfg.protocol = protocol;
    cfg.timeout_ms = 5_000;
    Client::new(cfg).unwrap().with_retry(RetryPolicy {
        max_retries: 2,
        base_ms: 1,
        max_ms: 5,
        max_retry_after_ms: 1_000,
    })
}

fn workspace() -> tempfile::TempDir {
    tempfile::Builder::new()
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap()
}

fn session(store: &Store) -> String {
    store.create_session("t", SessionSource::Native).unwrap().id
}

/// A fictitious RouterOS over telnet that keeps what it was told to run.
fn router() -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let ran = Arc::new(Mutex::new(Vec::new()));
    let log = ran.clone();
    std::thread::spawn(move || {
        const PROMPT: &str = "[admin@sim] > ";
        let Ok((mut s, _)) = l.accept() else { return };
        let _ = s.write_all(PROMPT.as_bytes());
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        while s.read(&mut b).is_ok_and(|n| n > 0) {
            match b[0] {
                b'\n' => {}
                b'\r' => {
                    let cmd = String::from_utf8_lossy(&std::mem::take(&mut line)).into_owned();
                    let listing = if cmd.starts_with("/ip address print") {
                        " 0   127.0.0.1/8    127.0.0.0    ether1\r\n"
                    } else {
                        ""
                    };
                    let _ = s.write_all(format!("{cmd}\r\n{listing}{PROMPT}").as_bytes());
                    if !cmd.is_empty() {
                        log.lock().unwrap().push(cmd);
                    }
                }
                k => line.push(k),
            }
        }
    });
    (port, ran)
}

/// One scratch data folder for the whole binary: tests run side by side.
fn home() {
    static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let dir = HOME.get_or_init(workspace);
    std::env::set_var("ZERITH_HOME", dir.path().join("home"));
}

/// Runs one turn in Bypass mode, denying every prompt; returns the prompts and
/// the tool results.
fn turn(responses: Vec<String>) -> (Vec<String>, Vec<String>) {
    let dir = workspace();
    let fake = serve(responses);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, dir.path());
    let (tx, gate) = approval_channel();
    let reg = Registry::new();
    let (mut asked, mut results) = (Vec::new(), Vec::new());
    run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext::default(),
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&policy),
            approvals: Some(&gate),
            ..Default::default()
        },
        &sid,
        "m",
        "ajuste as portas",
        &Cancel::default(),
        |e| match e {
            RunEvent::ApprovalNeeded { id, summary, .. } => {
                asked.push(summary);
                let tx = tx.clone();
                std::thread::spawn(move || tx.answer(id, Approval::Deny));
            }
            RunEvent::ToolResult { .. } => results.push(format!("{e:?}")),
            _ => {}
        },
    )
    .unwrap();
    (asked, results)
}

#[test]
fn bypass_still_asks_before_cutting_its_own_way_in() {
    home();
    let (port, ran) = router();
    let routine = "print(net_broadcast(vendor='mikrotik', command=ARGS['cmd']))";
    zerith_runtime::routines::save(
        &zerith_runtime::routines::dir(),
        "porta",
        "desliga uma porta; args: cmd",
        routine,
    )
    .unwrap();
    let run = |id, command: &str| {
        calls(&[(
            id,
            "net_broadcast",
            json!({"vendor": "mikrotik", "command": command}),
        )])
    };
    let by_routine = |id, command: &str| {
        calls(&[(
            id,
            "execute_code",
            json!({"routine": "porta", "args": {"cmd": command}}),
        )])
    };
    let (asked, results) = turn(vec![
        calls(&[(
            "c",
            "net_connect",
            json!({"host": "127.0.0.1", "port": port, "vendor": "mikrotik",
                   "transport": "telnet", "user": "admin"}),
        )]),
        run("a", "/ip address print"),
        run("b", "/interface disable ether5"),
        run("d", "/interface disable ether1"),
        by_routine("e", "/interface disable ether7"),
        by_routine("f", "/interface disable ether1"),
        text("feito"),
    ]);
    let ran = ran.lock().unwrap().join(" | ");
    assert_eq!(asked.len(), 2, "{asked:?} / {ran} / {results:?}");
    assert!(asked.iter().all(|a| a.contains("gerência")), "{asked:?}");
    assert!(ran.contains("disable ether5"), "{ran}");
    assert!(ran.contains("disable ether7"), "{ran} {results:?}");
    assert!(!ran.contains("disable ether1"), "{ran}");
}

/// The first run writes and keeps the script; the next one only names it.
#[test]
fn a_script_saved_on_the_first_run_is_named_on_the_next() {
    home();
    let (asked, results) = turn(vec![
        calls(&[(
            "a",
            "execute_code",
            json!({"code": "print('ola ' + ARGS['nome'])", "args": {"nome": "um"},
                   "save_as": "saudar", "description": "cumprimenta; args: nome"}),
        )]),
        calls(&[(
            "b",
            "execute_code",
            json!({"routine": "saudar", "args": {"nome": "dois"}}),
        )]),
        text("feito"),
    ]);
    assert!(asked.is_empty(), "{asked:?}");
    let all = results.join("\n");
    assert!(all.contains("rotina `saudar` salva"), "{all}");
    assert!(all.contains("ola dois"), "{all}");
}
