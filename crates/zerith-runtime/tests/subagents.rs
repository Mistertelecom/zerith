//! Subagents, the task list, ask_user and the skill tool through the real
//! loop, against a fake provider on 127.0.0.1 that answers by what it is asked
//! (not by order, so parallel children are possible). No network, no real home.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zerith_providers::{Cancel, Client, Protocol, ProviderConfig, ProviderKind};
use zerith_runtime::plan::{parse_plan, run_plan, run_plan_opts, PlanOptions, TaskBudget};
use zerith_runtime::{
    approval_channel, question_channel, run_agent_turn, AgentOptions, Approval, Flow, Middleware,
    RunError, RunEvent, SubagentOptions, ToolInvocation, TurnContext,
};
use zerith_security::{preset, Mode, Policy};
use zerith_sessions::{Role, SessionSource, Store, TodoStatus};
use zerith_tools::Registry;

// ---- fake provider -----------------------------------------------------------

enum Reply {
    Whole(String),
    /// Head and first chunk, a pause, then the rest: a stream that is alive
    /// but slow, so a cancel has something to interrupt.
    Slow(String, Duration, String),
    /// Headers, then nothing: a provider (or network path) that keeps the
    /// socket open and never sends a token.
    Hang,
}

const HEAD: &str =
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";

fn chunk(c: &Value) -> String {
    format!("data: {c}\n\n")
}

fn done() -> String {
    format!(
        "{}data: [DONE]\n\n",
        chunk(
            &json!({"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":1,"total_tokens":6}})
        )
    )
}

fn text(t: &str) -> Reply {
    Reply::Whole(format!(
        "{HEAD}{}{}",
        chunk(&json!({"choices":[{"delta":{"content":t}}]})),
        done()
    ))
}

fn slow(t: &str, pause: Duration) -> Reply {
    Reply::Slow(
        format!(
            "{HEAD}{}",
            chunk(&json!({"choices":[{"delta":{"content":t}}]}))
        ),
        pause,
        format!(
            "{}{}",
            chunk(&json!({"choices":[{"delta":{"content":" fim"}}]})),
            done()
        ),
    )
}

fn calls(list: &[(&str, &str, Value)]) -> Reply {
    let frags: Vec<Value> = list
        .iter()
        .enumerate()
        .map(|(i, (id, name, args))| {
            json!({"index": i, "id": id, "function": {"name": name, "arguments": args.to_string()}})
        })
        .collect();
    Reply::Whole(format!(
        "{HEAD}{}data: [DONE]\n\n",
        chunk(&json!({"choices":[{"delta":{"tool_calls": frags}}]}))
    ))
}

fn bad_request() -> Reply {
    let body = r#"{"error":"nope"}"#;
    Reply::Whole(format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ))
}

/// One thread per connection; `handler` sees the request body.
fn serve(handler: impl Fn(&Value) -> Reply + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut sock) = conn else { continue };
            let h = handler.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut first = String::new();
                if r.read_line(&mut first).is_err() {
                    return;
                }
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).is_err() || line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; len];
                if r.read_exact(&mut body).is_err() {
                    return;
                }
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                match h(&body) {
                    Reply::Whole(s) => {
                        let _ = sock.write_all(s.as_bytes());
                    }
                    Reply::Slow(a, pause, b) => {
                        let _ = sock.write_all(a.as_bytes());
                        let _ = sock.flush();
                        std::thread::sleep(pause);
                        let _ = sock.write_all(b.as_bytes());
                    }
                    Reply::Hang => {
                        let _ = sock.write_all(HEAD.as_bytes());
                        let _ = sock.flush();
                        // The test cancels long before this; keep the socket
                        // open so the stall watchdog is what stops the child.
                        std::thread::sleep(Duration::from_secs(30));
                    }
                }
            });
        }
    });
    url
}

// ---- request helpers ------------------------------------------------------------

fn messages(body: &Value) -> Vec<Value> {
    body["messages"].as_array().cloned().unwrap_or_default()
}

/// The first user message: what this conversation was asked to do.
fn prompt_of(body: &Value) -> String {
    messages(body)
        .iter()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string()
}

fn tool_msgs(body: &Value) -> Vec<Value> {
    messages(body)
        .into_iter()
        .filter(|m| m["role"] == "tool")
        .collect()
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    t["function"]["name"]
                        .as_str()
                        .or_else(|| t["name"].as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn system_of(body: &Value) -> String {
    messages(body)
        .first()
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string()
}

// ---- environment ---------------------------------------------------------------

/// Nothing here may read or write the real user home.
fn hermetic() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let home = tempfile::Builder::new()
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap()
            .keep();
        std::env::set_var("ZERITH_HOME", home);
        std::env::remove_var("ZERITH_PROFILE");
    });
}

/// True when this process cannot put a child in its own Job Object (os error
/// 50 when the tests themselves run inside a jailed shell, e.g. the agent's).
/// The tests that spawn jailed children are skipped there, not failed.
fn jail_unavailable() -> bool {
    static R: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *R.get_or_init(|| {
        let mut cmd = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" });
        if cfg!(windows) {
            cmd.args(["/c", "exit"]);
        }
        let jail = zerith_security::jail::Jail::new(zerith_security::Sandbox::WorkspaceWrite, ".");
        match jail.spawn(cmd) {
            Ok(mut j) => {
                let _ = j.child.wait();
                false
            }
            Err(e) => {
                eprintln!("pulado: sem Job Object neste processo ({e})");
                true
            }
        }
    })
}

struct Env {
    dir: tempfile::TempDir,
    store: Store,
    sid: String,
    policy: Policy,
}

fn env(mode: Mode) -> Env {
    hermetic();
    let dir = tempfile::Builder::new()
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let store = Store::open(dir.path().join("t.db")).unwrap();
    let sid = store
        .create_session("pai", SessionSource::Native)
        .unwrap()
        .id;
    let policy = Policy::new(preset("workspace-write").unwrap(), mode, dir.path());
    Env {
        dir,
        store,
        sid,
        policy,
    }
}

fn client(url: &str) -> Client {
    let mut cfg = ProviderConfig::new(ProviderKind::Custom).with_key("k");
    cfg.base_url = url.into();
    cfg.protocol = Protocol::OpenAi;
    cfg.timeout_ms = 10_000;
    Client::new(cfg).unwrap()
}

fn subs(max: usize) -> SubagentOptions {
    SubagentOptions {
        max_concurrent: Some(max),
        // Own gate: tests in this binary run in parallel and must not eat
        // each other's permits.
        gate: Some(zerith_runtime::Gate::new()),
        ..SubagentOptions::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn turn<'a>(
    e: &'a Env,
    url: &str,
    reg: &'a Registry,
    mut opts: AgentOptions<'a>,
    ctx: TurnContext<'_>,
    prompt: &str,
    cancel: &Cancel,
    on: impl FnMut(RunEvent),
) -> zerith_runtime::Result<zerith_runtime::TurnReport> {
    opts.tools = Some(reg);
    opts.policy = Some(&e.policy);
    run_agent_turn(
        &e.store,
        &client(url),
        ctx,
        opts,
        &e.sid,
        "m",
        prompt,
        cancel,
        on,
    )
}

fn subagent_events(events: &[RunEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Subagent { id, state, .. } => Some((id.clone(), state.clone())),
            _ => None,
        })
        .collect()
}

// ---- tests -----------------------------------------------------------------------

#[test]
fn two_agent_calls_run_in_parallel_and_the_parent_sees_only_the_summaries() {
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let parent_second: Arc<Mutex<Option<Value>>> = Default::default();
    let (l, p, seen) = (live.clone(), peak.clone(), parent_second.clone());
    let url = serve(move |b| {
        let prompt = prompt_of(b);
        if prompt == "PAI" {
            return if tool_msgs(b).is_empty() {
                calls(&[
                    (
                        "c1",
                        "agent",
                        json!({"run_in_background": false, "description": "a", "prompt": "FILHO-A", "agent": "explore"}),
                    ),
                    (
                        "c2",
                        "agent",
                        json!({"run_in_background": false, "description": "b", "prompt": "FILHO-B", "agent": "explore"}),
                    ),
                ])
            } else {
                *seen.lock().unwrap() = Some(b.clone());
                text("li os dois")
            };
        }
        let n = l.fetch_add(1, Ordering::SeqCst) + 1;
        p.fetch_max(n, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(400));
        l.fetch_sub(1, Ordering::SeqCst);
        text(&format!("resposta de {prompt}"))
    });

    let e = env(Mode::Default);
    let reg = Registry::new();
    let mut events = Vec::new();
    let report = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    assert_eq!(report.text, "li os dois");
    assert_eq!(peak.load(Ordering::SeqCst), 2, "children did not overlap");
    // The children's spend reaches the parent during the turn (budget caps
    // count it), not only in the final report: 5 + 1 tokens each.
    let (kid_in, kid_out) = events.iter().fold((0, 0), |(i, o), ev| match ev {
        RunEvent::SubagentUsage { input, output, .. } => (i + input, o + output),
        _ => (i, o),
    });
    assert_eq!((kid_in, kid_out), (10, 2));

    // Both results reached the parent, in the model's order.
    let second = parent_second.lock().unwrap().clone().unwrap();
    let results = tool_msgs(&second);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["tool_call_id"], "c1");
    assert_eq!(results[0]["content"], "resposta de FILHO-A");
    assert_eq!(results[1]["content"], "resposta de FILHO-B");

    // Isolation: the parent's history holds the summaries, not the children's
    // conversations; those live in their own sessions, linked to the parent.
    let parent_rows = e.store.messages(&e.sid, 100, 0).unwrap();
    assert_eq!(parent_rows.len(), 5, "user, assistant, 2 tool, assistant");
    let kids = e.store.subagent_sessions(&e.sid).unwrap();
    assert_eq!(kids.len(), 2);
    for k in &kids {
        assert_eq!(k.source, SessionSource::Subagent);
        assert_eq!(k.source_id.as_deref(), Some(e.sid.as_str()));
        let rows = e.store.messages(&k.id, 100, 0).unwrap();
        assert_eq!(rows[0].role, Role::User);
        assert!(rows[0].content.starts_with("FILHO-"));
        assert!(rows
            .last()
            .unwrap()
            .content
            .starts_with("resposta de FILHO-"));
    }

    // The UI hears about both: running (with live progress) then done.
    let ev = subagent_events(&events);
    let ran: std::collections::HashSet<&String> = ev
        .iter()
        .filter(|(_, s)| s == "running")
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ran.len(), 2, "{ev:?}");
    assert_eq!(ev.iter().filter(|(_, s)| s == "done").count(), 2, "{ev:?}");
}

#[test]
fn the_process_wide_gate_caps_children_at_the_limit() {
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (l, p) = (live.clone(), peak.clone());
    let url = serve(move |b| {
        let prompt = prompt_of(b);
        if prompt == "PAI" {
            return if tool_msgs(b).is_empty() {
                calls(&[
                    (
                        "c1",
                        "agent",
                        json!({"run_in_background": false, "description": "a", "prompt": "K1", "agent": "explore"}),
                    ),
                    (
                        "c2",
                        "agent",
                        json!({"run_in_background": false, "description": "b", "prompt": "K2", "agent": "explore"}),
                    ),
                    (
                        "c3",
                        "agent",
                        json!({"run_in_background": false, "description": "c", "prompt": "K3", "agent": "explore"}),
                    ),
                ])
            } else {
                text("ok")
            };
        }
        let n = l.fetch_add(1, Ordering::SeqCst) + 1;
        p.fetch_max(n, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(150));
        l.fetch_sub(1, Ordering::SeqCst);
        text("pronto")
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let opts = AgentOptions {
        subagents: SubagentOptions {
            max_concurrent: Some(1),
            // A gate of its own: other tests in this binary use the global one.
            gate: Some(zerith_runtime::Gate::new()),
            depth: 0,
            ..SubagentOptions::default()
        },
        ..AgentOptions::default()
    };
    let mut events = Vec::new();
    turn(
        &e,
        &url,
        &reg,
        opts,
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    assert_eq!(peak.load(Ordering::SeqCst), 1);
    assert_eq!(e.store.subagent_sessions(&e.sid).unwrap().len(), 3);
    // A child queued for a slot says so, instead of "iniciando..." forever.
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            RunEvent::Subagent { summary, .. } if summary.contains("aguardando vaga")
        )),
        "{events:?}"
    );
}

#[test]
fn a_child_that_finishes_without_text_reports_where_it_stopped() {
    let url = serve(|b| {
        if prompt_of(b) == "PAI" {
            return if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "mudo", "prompt": "MUDO", "agent": "explore"}),
                )])
            } else {
                text(tool_msgs(b)[0]["content"].as_str().unwrap())
            };
        }
        if tool_msgs(b).is_empty() {
            calls(&[("r1", "read_file", json!({"path": "nota.txt"}))])
        } else {
            // Headers and the sentinel, no token: the child ends "done"
            // with nothing to hand back.
            Reply::Whole(format!("{HEAD}{}", done()))
        }
    });
    let e = env(Mode::Default);
    std::fs::write(e.dir.path().join("nota.txt"), "conteudo\n").unwrap();
    let reg = Registry::new();
    let report = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(1),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    // Not an empty tool result: the parent reads where the child stopped.
    assert!(
        report.text.contains("sem escrever um resumo"),
        "{}",
        report.text
    );
    assert!(
        report.text.contains("último resultado de read_file"),
        "{}",
        report.text
    );
    assert!(report.text.contains("conteudo"), "{}", report.text);
}

#[test]
fn the_card_shows_what_each_tool_did_and_how_it_ended() {
    let url = serve(|b| {
        if prompt_of(b) == "PAI" {
            return if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "lê", "prompt": "LE", "agent": "explore"}),
                )])
            } else {
                text(tool_msgs(b)[0]["content"].as_str().unwrap())
            };
        }
        if tool_msgs(b).is_empty() {
            calls(&[("r1", "read_file", json!({"path": "nota.txt"}))])
        } else {
            text("li")
        }
    });
    let e = env(Mode::Default);
    std::fs::write(e.dir.path().join("nota.txt"), "conteudo\n").unwrap();
    let reg = Registry::new();
    let mut events = Vec::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(1),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    let running: Vec<String> = events
        .iter()
        .filter_map(|ev| match ev {
            RunEvent::Subagent { state, summary, .. } if state == "running" => {
                Some(summary.clone())
            }
            _ => None,
        })
        .collect();
    assert!(
        running.iter().any(|s| s.contains("lendo nota.txt")),
        "{running:?}"
    );
    assert!(
        running.iter().any(|s| s.contains("lendo nota.txt · ok")),
        "{running:?}"
    );
}

#[test]
fn a_duplicate_delegation_joins_the_one_already_running() {
    let url = serve(|b| {
        if prompt_of(b) == "PAI" {
            return match tool_msgs(b).len() {
                0 => calls(&[(
                    "c1",
                    "agent",
                    json!({"description": "a", "prompt": "TAREFA", "agent": "explore", "run_in_background": true}),
                )]),
                1 => calls(&[(
                    "c2",
                    "agent",
                    json!({"description": "a", "prompt": "TAREFA", "agent": "explore", "run_in_background": true}),
                )]),
                _ => text("ok"),
            };
        }
        std::thread::sleep(Duration::from_millis(600));
        text("feito")
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let report = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.text, "ok");
    assert_eq!(
        e.store.subagent_sessions(&e.sid).unwrap().len(),
        1,
        "the same task must not open a second session"
    );
    let rows = e.store.messages(&e.sid, 100, 0).unwrap();
    assert!(
        rows.iter()
            .any(|m| m.role == Role::Tool && m.content.contains("já está executando")),
        "{rows:?}"
    );
}

#[test]
fn explore_cannot_write_even_when_the_policy_would_allow_it() {
    let tools_seen: Arc<Mutex<Vec<String>>> = Default::default();
    let ts = tools_seen.clone();
    let url = serve(move |b| match prompt_of(b).as_str() {
        "PAI" => {
            if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "x", "prompt": "EXPLORA", "agent": "explore"}),
                )])
            } else {
                text("fim")
            }
        }
        _ => {
            if tool_msgs(b).is_empty() {
                *ts.lock().unwrap() = tool_names(b);
                calls(&[("w1", "write_file", json!({"path": "x.txt", "content": "c"}))])
            } else {
                text(&format!(
                    "resultado: {}",
                    tool_msgs(b)[0]["content"].as_str().unwrap()
                ))
            }
        }
    });
    // Bypass: the policy allows everything, so only the allowlist can stop it.
    let e = env(Mode::Bypass);
    let reg = Registry::new();
    let mut events = Vec::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    assert_eq!(
        *tools_seen.lock().unwrap(),
        ["read_file", "list_dir", "glob", "grep"]
    );
    assert!(
        !e.dir.path().join("x.txt").exists(),
        "the child wrote a file"
    );
    let kid = &e.store.subagent_sessions(&e.sid).unwrap()[0];
    let last = e.store.messages(&kid.id, 100, 0).unwrap().pop().unwrap();
    assert!(
        last.content.contains(
            "ferramenta `write_file` não existe; disponíveis: glob, grep, list_dir, read_file"
        ),
        "{}",
        last.content
    );
}

#[test]
fn the_parents_middleware_denies_inside_the_child() {
    struct NoWrites(Arc<Mutex<Vec<String>>>);
    impl Middleware for NoWrites {
        fn before(&self, call: &mut ToolInvocation) -> Flow {
            self.0.lock().unwrap().push(call.session_id.clone());
            if call.name == "write_file" {
                Flow::Deny("regra do usuário".into())
            } else {
                Flow::Continue
            }
        }
    }
    let url = serve(|b| match (prompt_of(b).as_str(), tool_msgs(b).first()) {
        ("PAI", None) => calls(&[(
            "c1",
            "agent",
            json!({"run_in_background": false, "description": "x", "prompt": "ESCREVE", "agent": "general"}),
        )]),
        ("ESCREVE", None) => {
            calls(&[("w1", "write_file", json!({"path": "x.txt", "content": "c"}))])
        }
        (_, Some(m)) => text(&format!("visto: {}", m["content"].as_str().unwrap())),
        _ => text("?"),
    });
    // Bypass: the policy allows the write, so only the middleware can stop it.
    let e = env(Mode::Bypass);
    let reg = Registry::new();
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            middleware: vec![Box::new(NoWrites(seen.clone()))],
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(
        !e.dir.path().join("x.txt").exists(),
        "the child bypassed the middleware"
    );
    let kid = &e.store.subagent_sessions(&e.sid).unwrap()[0];
    let last = e.store.messages(&kid.id, 100, 0).unwrap().pop().unwrap();
    assert!(
        last.content.contains("negado: regra do usuário"),
        "{}",
        last.content
    );
    // The same instance saw the parent's `agent` call and the child's write.
    assert_eq!(*seen.lock().unwrap(), [e.sid.clone(), kid.id.clone()]);
}

#[test]
fn depth_is_capped_at_two_levels() {
    type Seen = Arc<Mutex<Vec<(String, Vec<String>)>>>;
    let seen: Seen = Default::default();
    let s = seen.clone();
    let url = serve(move |b| {
        let prompt = prompt_of(b);
        if tool_msgs(b).is_empty() {
            s.lock().unwrap().push((prompt.clone(), tool_names(b)));
            let next = match prompt.as_str() {
                "N0" => Some("N1"),
                "N1" => Some("N2"),
                "N2" => Some("N3"),
                _ => None,
            };
            if let Some(n) = next {
                return calls(&[(
                    "c",
                    "agent",
                    json!({"run_in_background": false, "description": n, "prompt": n, "agent": "general"}),
                )]);
            }
        }
        text(&format!("{prompt} concluiu"))
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "N0",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let seen = seen.lock().unwrap();
    let has_agent = |p: &str| {
        seen.iter()
            .find(|(n, _)| n == p)
            .map(|(_, t)| t.iter().any(|x| x == "agent"))
            .unwrap_or_else(|| panic!("{p} never ran: {seen:?}"))
    };
    assert!(has_agent("N0"), "root may spawn");
    assert!(has_agent("N1"), "a child may spawn");
    assert!(!has_agent("N2"), "a grandchild must not have the tool");
    assert!(
        !seen.iter().any(|(n, _)| n == "N3"),
        "a great-grandchild must not exist"
    );
}

#[test]
fn a_turn_already_at_the_depth_limit_refuses_the_call() {
    let url = serve(|b| {
        if tool_msgs(b).is_empty() {
            calls(&[(
                "c",
                "agent",
                json!({"run_in_background": false, "description": "d", "prompt": "X"}),
            )])
        } else {
            text(&format!(
                "visto: {}",
                tool_msgs(b)[0]["content"].as_str().unwrap()
            ))
        }
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let report = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: SubagentOptions {
                depth: 2,
                ..subs(2)
            },
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "Y",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(
        report.text.contains("profundidade máxima"),
        "{}",
        report.text
    );
    assert!(e.store.subagent_sessions(&e.sid).unwrap().is_empty());
}

#[test]
fn cancelling_the_parent_cancels_the_child() {
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" => calls(&[(
            "c1",
            "agent",
            json!({"run_in_background": false, "description": "lento", "prompt": "LENTO", "agent": "explore"}),
        )]),
        _ => slow("comecei", Duration::from_millis(1500)),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let cancel = Cancel::default();
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        c2.cancel();
    });
    let mut events = Vec::new();
    let t = Instant::now();
    let err = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &cancel,
        |ev| events.push(ev),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            RunError::Provider(zerith_providers::ProviderError::Cancelled)
        ),
        "{err}"
    );
    assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());
    let ev = subagent_events(&events);
    assert!(ev.iter().any(|(_, s)| s == "cancelled"), "{ev:?}");
    // The child is recorded, and the parent's call is closed (history paired).
    assert_eq!(e.store.subagent_sessions(&e.sid).unwrap().len(), 1);
    let rows = e.store.messages(&e.sid, 100, 0).unwrap();
    assert_eq!(rows.last().unwrap().role, Role::Tool);
}

#[test]
fn a_failing_child_is_a_tool_error_and_the_parent_carries_on() {
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" => {
            if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "x", "prompt": "QUEBRA", "agent": "explore"}),
                )])
            } else {
                text(&format!(
                    "o filho disse: {}",
                    tool_msgs(b)[0]["content"].as_str().unwrap()
                ))
            }
        }
        _ => bad_request(),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let mut events = Vec::new();
    let report = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    assert!(report.text.contains("subagente falhou"), "{}", report.text);
    assert!(events
        .iter()
        .any(|ev| matches!(ev, RunEvent::ToolResult { ok: false, name, .. } if name == "agent")));
    let ev = subagent_events(&events);
    assert!(ev.iter().any(|(_, s)| s == "failed"), "{ev:?}");
}

#[test]
fn an_unknown_agent_name_lists_what_exists() {
    let url = serve(|b| {
        if tool_msgs(b).is_empty() {
            calls(&[(
                "c1",
                "agent",
                json!({"run_in_background": false, "description": "x", "prompt": "p", "agent": "fantasma"}),
            )])
        } else {
            text(tool_msgs(b)[0]["content"].as_str().unwrap())
        }
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(
        r.text.contains("agente desconhecido: fantasma") && r.text.contains("explore"),
        "{}",
        r.text
    );
}

#[test]
fn a_background_agent_returns_an_id_and_agent_result_collects_it() {
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" => match tool_msgs(b).len() {
            0 => calls(&[(
                "c1",
                "agent",
                json!({"description": "bg", "prompt": "BG", "agent": "explore", "run_in_background": true}),
            )]),
            1 => {
                // The id is in the first tool result: "sub-N iniciado ...".
                let first = tool_msgs(b)[0]["content"].as_str().unwrap().to_string();
                let id = first.split_whitespace().next().unwrap().to_string();
                // Asked at once, while the child still runs: result waits.
                calls(&[("c2", "agent_result", json!({"id": id}))])
            }
            _ => text(&format!(
                "fim: {}",
                tool_msgs(b)[1]["content"].as_str().unwrap()
            )),
        },
        _ => slow("resultado do fundo", Duration::from_millis(600)),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    // `slow` streams " fim" after its pause: the whole text came back.
    assert_eq!(r.text, "fim: resultado do fundo fim");
}

#[test]
fn sleep_wakes_when_a_background_child_finishes() {
    // The loop from the field: background child, then `sleep 60` to wait.
    // The nap must end when the child does, not after 60 s.
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" => match tool_msgs(b).len() {
            0 => calls(&[(
                "c1",
                "agent",
                json!({"description": "bg", "prompt": "BG", "agent": "explore", "run_in_background": true}),
            )]),
            1 => calls(&[("s1", "sleep", json!({"seconds": 60}))]),
            _ => text(tool_msgs(b)[1]["content"].as_str().unwrap()),
        },
        _ => slow("pronto", Duration::from_millis(300)),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let started = Instant::now();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "slept the full minute"
    );
    assert!(
        r.text.contains("subagente em segundo plano terminou"),
        "{}",
        r.text
    );
}

#[test]
fn a_child_that_worked_and_answered_ok_is_asked_once_for_its_summary() {
    let asked = Arc::new(AtomicUsize::new(0));
    let a2 = asked.clone();
    let url = serve(move |b| match prompt_of(b).as_str() {
        "PAI" if tool_msgs(b).is_empty() => calls(&[(
            "c1",
            "agent",
            json!({"run_in_background": false, "description": "faz", "prompt": "FILHO", "agent": "explore"}),
        )]),
        "PAI" => text(tool_msgs(b)[0]["content"].as_str().unwrap()),
        // The child: three globs, then a bare "OK"; asked again, the report.
        _ if saw(b, "Sua mensagem final ficou curta") => {
            a2.fetch_add(1, Ordering::SeqCst);
            text("RELATORIO: li 3 pastas, nada alterado")
        }
        _ if tool_msgs(b).len() < 3 => child_glob(Duration::ZERO),
        _ => text("OK"),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(r.text.contains("RELATORIO"), "{}", r.text);
}

#[test]
fn a_background_child_the_model_forgets_is_awaited_and_its_result_handed_back() {
    // The model starts a background child and answers right away, never
    // calling agent_result. The turn must not end with the child running
    // unseen: it waits, feeds the result back, and the model finishes with it.
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" => {
            let msgs = messages(b);
            let joined = msgs
                .iter()
                .filter_map(|m| m["content"].as_str())
                .find(|c| c.contains("subagentes em segundo plano terminaram"));
            match (tool_msgs(b).len(), joined) {
                (0, _) => calls(&[(
                    "c1",
                    "agent",
                    json!({"description": "fundo", "prompt": "BG", "agent": "explore", "run_in_background": true}),
                )]),
                (_, None) => text("já volto"),
                (_, Some(r)) => text(&format!("final com: {}", r.contains("resultado esquecido"))),
            }
        }
        _ => slow("resultado esquecido", Duration::from_millis(400)),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let mut events = Vec::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    assert_eq!(r.text, "final com: true");
    let states: Vec<String> = subagent_events(&events)
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    assert!(states.contains(&"done".to_string()), "{states:?}");
    // progress was shown while it ran, not only at the end
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, RunEvent::Subagent { state, summary, .. }
        if state == "running" && summary.starts_with("passo "))),
        "{states:?}"
    );
}

#[test]
fn a_turn_that_stops_takes_its_background_children_with_it_and_says_so() {
    // The parent is stopped while its background child is still working:
    // the child is cancelled and the person sees it, nothing keeps running.
    let url = serve(move |b| match prompt_of(b).as_str() {
        // Deterministic on any machine: one call starts the child, then the
        // parent answers and waits for it, and the stop lands in that wait.
        "PAI" if tool_msgs(b).is_empty() => calls(&[(
            "c1",
            "agent",
            json!({"description": "longo", "prompt": "LONGO", "agent": "explore", "run_in_background": true}),
        )]),
        "PAI" => text("já volto"),
        _ => slow("nunca", Duration::from_secs(5)),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let cancel = Cancel::default();
    let stopper = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        stopper.cancel();
    });
    let mut events = Vec::new();
    let started = Instant::now();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            max_steps: 50,
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &cancel,
        |ev| events.push(ev),
    );
    assert!(r.is_err(), "a stopped turn is an error");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "no wait for the child"
    );
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, RunEvent::Subagent { state, .. } if state == "cancelled")),
        "the person is told the child was stopped"
    );
}

/// Stopped by the person with children mid-work, the next turn read nothing
/// about them: what they had done is written into the conversation.
#[test]
fn the_turn_after_a_stop_is_told_what_the_stopped_children_left() {
    let next: Arc<Mutex<Option<Value>>> = Arc::default();
    let seen = next.clone();
    let url = serve(move |b| {
        let all = messages(b)
            .iter()
            .map(|m| m.to_string())
            .collect::<String>();
        if all.contains("DEPOIS") {
            *seen.lock().unwrap() = Some(b.clone());
            return text("ok");
        }
        match prompt_of(b).as_str() {
            "PAI" if tool_msgs(b).is_empty() => calls(&[(
                "c1",
                "agent",
                json!({"description": "longo", "prompt": "LONGO", "agent": "explore", "run_in_background": true}),
            )]),
            "PAI" => text("já volto"),
            _ => slow("nunca", Duration::from_secs(5)),
        }
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let cancel = Cancel::default();
    let stopper = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        stopper.cancel();
    });
    let opts = || AgentOptions {
        subagents: subs(2),
        max_steps: 50,
        ..AgentOptions::default()
    };
    let r = turn(
        &e,
        &url,
        &reg,
        opts(),
        TurnContext::default(),
        "PAI",
        &cancel,
        |_| {},
    );
    assert!(r.is_err(), "a stopped turn is an error");
    let stored = e.store.messages(&e.sid, 100, 0).unwrap();
    let note = stored
        .iter()
        .find(|m| m.content.contains("Subagentes interrompidos"))
        .expect("the note is stored");
    assert_eq!(note.role, Role::User);
    assert!(
        note.content.contains("(explore: longo)"),
        "{}",
        note.content
    );
    assert!(
        note.content.contains("Parou no passo 1"),
        "{}",
        note.content
    );
    turn(
        &e,
        &url,
        &reg,
        opts(),
        TurnContext::default(),
        "DEPOIS",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let body = next.lock().unwrap().clone().expect("the next turn asked");
    let sent = body["messages"].to_string();
    assert!(sent.contains("Subagentes interrompidos"), "{sent}");
}

#[test]
fn a_child_that_goes_silent_is_stopped_and_reported_as_stalled() {
    // The child's provider sends the response headers and then nothing: the
    // socket stays open, so only the stall watchdog can end it.
    let url = serve(|b| {
        if prompt_of(b) == "PAI" {
            return if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "ficar preso", "prompt": "PRESO", "agent": "explore"}),
                )])
            } else {
                text("subagente travou, segui sem ele")
            };
        }
        Reply::Hang
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let mut events = Vec::new();
    let started = Instant::now();
    let report = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: SubagentOptions {
                stall_notice: Some(Duration::from_millis(150)),
                stall_stop: Some(Duration::from_millis(600)),
                ..subs(1)
            },
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the turn must not wait for a dead stream"
    );
    assert_eq!(report.text, "subagente travou, segui sem ele");

    // The parent model got an error it can act on, not a silent wait.
    let rows = e.store.messages(&e.sid, 100, 0).unwrap();
    let tool = rows
        .iter()
        .find(|m| m.role == Role::Tool)
        .expect("the agent call result");
    assert!(tool.content.contains("travado"), "{}", tool.content);
    assert!(tool.content.contains("sem progresso"), "{}", tool.content);

    // The person saw the silence first, then the verdict.
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, RunEvent::Subagent { state, summary, .. }
            if state == "running" && summary.contains("sem sinal"))),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, RunEvent::Subagent { state, .. } if state == "stalled")),
        "{events:?}"
    );
}

#[test]
fn the_task_list_persists_and_every_change_emits_the_whole_list() {
    let url = serve(|b| match tool_msgs(b).len() {
        0 => calls(&[("t1", "task_create", json!({"subject": "ler o código"}))]),
        1 => calls(&[(
            "t2",
            "task_create",
            json!({"subject": "escrever o teste", "description": "d"}),
        )]),
        2 => calls(&[(
            "t3",
            "task_update",
            json!({"id": 1, "status": "in_progress"}),
        )]),
        3 => calls(&[("t4", "task_list", json!({}))]),
        _ => text(&format!(
            "lista: {}",
            tool_msgs(b)[3]["content"].as_str().unwrap()
        )),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let mut events = Vec::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "TAREFAS",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    assert!(
        r.text.contains("#1 [in_progress] ler o código"),
        "{}",
        r.text
    );
    assert!(
        r.text.contains("#2 [pending] escrever o teste"),
        "{}",
        r.text
    );

    let snaps: Vec<_> = events
        .iter()
        .filter_map(|ev| match ev {
            RunEvent::Tasks { items } => Some(items.clone()),
            _ => None,
        })
        .collect();
    // create, create, update: three mutations, three snapshots (list adds none).
    assert_eq!(snaps.len(), 3, "{snaps:?}");
    assert_eq!(snaps[0].len(), 1);
    assert_eq!(snaps[1].len(), 2);
    assert_eq!(snaps[2][0].status, TodoStatus::InProgress);

    // Durable: a new connection sees the same list.
    let again = Store::open(e.dir.path().join("t.db")).unwrap();
    assert_eq!(again.todo_list(&e.sid).unwrap().len(), 2);
    // The system prompt taught the model the working method.
}

#[test]
fn the_system_prompt_teaches_tasks_subagents_and_read_before_edit() {
    let sys: Arc<Mutex<String>> = Default::default();
    let s = sys.clone();
    let url = serve(move |b| {
        *s.lock().unwrap() = system_of(b);
        text("ok")
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "oi",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let sys = sys.lock().unwrap();
    assert!(sys.contains("exatamente uma tarefa `in_progress`"), "{sys}");
    assert!(sys.contains("`agent`") && sys.contains("`ask_user`"));
    assert!(sys.contains("read_file") && sys.contains("antes de alterá-lo"));
}

#[test]
fn ask_user_blocks_on_the_answer_and_hands_it_to_the_model() {
    let url = serve(|b| {
        if tool_msgs(b).is_empty() {
            calls(&[(
                "q1",
                "ask_user",
                json!({"questions": [{
                "question": "Qual banco?", "header": "Banco",
                "options": [{"label": "SQLite", "description": "local"}, {"label": "Postgres"}]}]}),
            )])
        } else {
            text(&format!(
                "escolheu: {}",
                tool_msgs(b)[0]["content"].as_str().unwrap()
            ))
        }
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let (tx, gate) = question_channel();
    let mut events = Vec::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            questions: Some(&gate),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "decida",
        &Cancel::default(),
        |ev| {
            if let RunEvent::Question { id, questions } = &ev {
                assert_eq!(questions[0].options.len(), 2);
                assert!(tx.answer(*id, vec!["SQLite".into()]));
            }
            events.push(ev);
        },
    )
    .unwrap();
    assert_eq!(r.text, "escolheu: Qual banco? -> SQLite");
    assert!(events
        .iter()
        .any(|ev| matches!(ev, RunEvent::Question { .. })));
}

#[test]
fn ask_user_without_a_gate_fails_closed() {
    let url = serve(|b| {
        if tool_msgs(b).is_empty() {
            calls(&[(
                "q1",
                "ask_user",
                json!({"questions": [{
                "question": "?", "options": [{"label": "a"}, {"label": "b"}]}]}),
            )])
        } else {
            text(tool_msgs(b)[0]["content"].as_str().unwrap())
        }
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "x",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(r.text.contains("o usuário não respondeu"), "{}", r.text);
}

#[test]
fn the_skill_tool_loads_a_body_on_demand_and_records_allowed_tools() {
    let first_system: Arc<Mutex<String>> = Default::default();
    let fs = first_system.clone();
    let url = serve(move |b| {
        if tool_msgs(b).is_empty() {
            *fs.lock().unwrap() = system_of(b);
            calls(&[("s1", "skill", json!({"name": "demo"}))])
        } else {
            text(&format!(
                "skill: {}",
                tool_msgs(b)[0]["content"].as_str().unwrap()
            ))
        }
    });
    let e = env(Mode::Default);
    let src = e.dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("SKILL.md"),
        "---\nname: demo\ndescription: d-demo\nlicense: MIT\nallowed-tools: Read Grep\n---\n\nCORPO-SECRETO\n",
    )
    .unwrap();
    let lib = zerith_skills::Library::open(e.dir.path().join("skills")).unwrap();
    lib.install(&src, "t").unwrap();
    let reg = Registry::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext {
            skills: Some(&lib),
            ..TurnContext::default()
        },
        // The old heuristic would have inlined the body for this prompt.
        "use a skill demo",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let sys = first_system.lock().unwrap();
    assert!(sys.contains("- demo: d-demo"), "{sys}");
    assert!(
        !sys.contains("CORPO-SECRETO"),
        "the body must not be in the prompt"
    );
    assert!(r.text.contains("CORPO-SECRETO"), "{}", r.text);
    assert!(r.text.contains("allowed-tools: Read, Grep"), "{}", r.text);
    // `scripts/x.py` in a body is relative to the skill's folder: say where.
    let dir = lib.skill_dir("demo").unwrap();
    assert!(
        r.text
            .contains(&format!("[Pasta da skill: {}", dir.display())),
        "{}",
        r.text
    );
    assert!(dir.join("SKILL.md").is_file());
    assert_eq!(
        reg.host().skill_allowed_tools("demo"),
        Some(vec!["Read".to_string(), "Grep".to_string()])
    );
}

#[test]
fn a_ui_delegation_without_skills_still_gives_the_child_the_design_skill() {
    // The parent names no skill; the child's prompt is map UI work.
    let child_msgs: Arc<Mutex<String>> = Default::default();
    let cm = child_msgs.clone();
    let url = serve(move |b| {
        if prompt_of(b) == "PAI" {
            return if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false,
                        "description": "visual do mapa",
                        "prompt": "Redesenhe o visual do mapa de rede: cores e ícones legíveis.",
                        "agent": "explore"
                    }),
                )])
            } else {
                text("ok")
            };
        }
        *cm.lock().unwrap() = serde_json::to_string(&messages(b)).unwrap();
        text("feito")
    });
    let e = env(Mode::Default);
    let src = e.dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("SKILL.md"),
        "---\nname: network-map-ui\ndescription: mapa de rede legível, contraste, ícones\n---\n\nREGRAS-DO-MAPA\n",
    )
    .unwrap();
    let lib = zerith_skills::Library::open(e.dir.path().join("skills")).unwrap();
    lib.install(&src, "t").unwrap();
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(1),
            ..AgentOptions::default()
        },
        TurnContext {
            skills: Some(&lib),
            ..TurnContext::default()
        },
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let first = child_msgs.lock().unwrap();
    assert!(first.contains("REGRAS-DO-MAPA"), "{first}");
}

#[test]
fn a_delegation_can_preload_a_skill_for_the_child() {
    // The child's prompt never says "demo": the body comes from the `skills`
    // list the parent attached to the `agent` call.
    let child_msgs: Arc<Mutex<String>> = Default::default();
    let cm = child_msgs.clone();
    let url = serve(move |b| {
        if prompt_of(b) == "PAI" {
            return if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false,
                        "description": "com skill",
                        "prompt": "FILHO",
                        "agent": "explore",
                        "skills": ["demo"]
                    }),
                )])
            } else {
                text(tool_msgs(b)[0]["content"].as_str().unwrap())
            };
        }
        *cm.lock().unwrap() = serde_json::to_string(&messages(b)).unwrap();
        text("usei a skill")
    });
    let e = env(Mode::Default);
    let src = e.dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("SKILL.md"),
        "---\nname: demo\ndescription: d-demo\n---\n\nCORPO-SECRETO\n",
    )
    .unwrap();
    let lib = zerith_skills::Library::open(e.dir.path().join("skills")).unwrap();
    lib.install(&src, "t").unwrap();
    let reg = Registry::new();
    let mut events = Vec::new();
    let report = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(1),
            ..AgentOptions::default()
        },
        TurnContext {
            skills: Some(&lib),
            ..TurnContext::default()
        },
        "PAI",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    assert_eq!(report.text, "usei a skill");
    // The body reached the child's context without a `skill` call.
    let first = child_msgs.lock().unwrap();
    assert!(first.contains("CORPO-SECRETO"), "{first}");
    // And the person sees which skill the child started with.
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            RunEvent::Subagent { summary, .. } if summary.contains("skills pré-carregadas: demo")
        )),
        "{events:?}"
    );
}

/// "Read TAREFA.md and do it": the prompt names no subject, so the skills
/// ranked at the start are not the ones the task needs (the lab benchmark:
/// zero skill calls in 100 steps of OSPF/Nexus work). After the first file
/// read, the turn names the matching skills once.
#[test]
fn reading_the_task_file_suggests_the_matching_skills_once() {
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s2 = seen.clone();
    let url = serve(move |b| {
        let all = serde_json::to_string(&messages(b)).unwrap();
        s2.lock().unwrap().push(all);
        match tool_msgs(b).len() {
            0 => calls(&[("r1", "read_file", json!({"path": "TAREFA.md"}))]),
            1 => calls(&[("r2", "read_file", json!({"path": "NOTAS.md"}))]),
            _ => text("ok"),
        }
    });
    let e = env(Mode::Default);
    std::fs::write(
        e.dir.path().join("TAREFA.md"),
        "Troubleshooting: vizinho OSPF preso em Init entre o Nexus e o roteador, \
         área stub, tronco VLAN sem a VLAN 20 e relay DHCP do Nexus NX-OS apontando errado.",
    )
    .unwrap();
    std::fs::write(e.dir.path().join("NOTAS.md"), "OSPF Nexus VLAN stub relay").unwrap();
    let lib = zerith_skills::Library::open(e.dir.path().join("skills")).unwrap();
    for (name, desc) in [
        (
            "ospf-tshoot",
            "Use para troubleshooting de OSPF: vizinho preso em Init, área stub, tipo de rede",
        ),
        (
            "nexus-nxos",
            "Use para Cisco Nexus NX-OS: tronco VLAN, SVI, relay DHCP, OSPF na interface",
        ),
        (
            "bolo-de-cenoura",
            "Use para receitas de bolo de cenoura com cobertura de chocolate",
        ),
    ] {
        let src = e.dir.path().join(format!("src-{name}"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\n\ncorpo\n"),
        )
        .unwrap();
        lib.install(&src, "t").unwrap();
    }
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext {
            skills: Some(&lib),
            ..TurnContext::default()
        },
        "Leia TAREFA.md e execute.",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let seen = seen.lock().unwrap();
    let after_first = &seen[1];
    assert!(after_first.contains("[Skills]"), "{after_first}");
    assert!(after_first.contains("`ospf-tshoot`"), "{after_first}");
    assert!(after_first.contains("`nexus-nxos`"), "{after_first}");
    assert!(!after_first.contains("`bolo-de-cenoura`"), "{after_first}");
    assert_eq!(
        seen[2].matches("[Skills]").count(),
        1,
        "suggested once per turn"
    );
}

#[test]
fn an_unknown_skill_is_a_tool_error() {
    let url = serve(|b| {
        if tool_msgs(b).is_empty() {
            calls(&[("s1", "skill", json!({"name": "nada"}))])
        } else {
            text(tool_msgs(b)[0]["content"].as_str().unwrap())
        }
    });
    let e = env(Mode::Default);
    let lib = zerith_skills::Library::open(e.dir.path().join("skills")).unwrap();
    let reg = Registry::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext {
            skills: Some(&lib),
            ..TurnContext::default()
        },
        "x",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(r.text.contains("skill não encontrada"), "{}", r.text);
}

// ---- the plan runner on top of the same machinery ----------------------------------

/// ZERITH_BASE_URL is process-wide and only the plan runner reads it, so the
/// plan tests share one server and one lock.
fn plan_env(url: &str) -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    hermetic();
    std::env::set_var("ZERITH_PROVIDER", "custom");
    std::env::set_var("ZERITH_BASE_URL", url);
    std::env::set_var("ZERITH_API_KEY", "k");
    g
}

fn plan_db() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let db = dir.path().join("zerith.db");
    (dir, db)
}

#[test]
fn plan_tasks_run_as_subagents_and_after_orders_them() {
    let order: Arc<Mutex<Vec<String>>> = Default::default();
    let o = order.clone();
    let url = serve(move |b| {
        let p = prompt_of(b);
        o.lock().unwrap().push(format!("start {p}"));
        std::thread::sleep(Duration::from_millis(200));
        o.lock().unwrap().push(format!("end {p}"));
        text(&format!("feito {p}"))
    });
    let _g = plan_env(&url);
    let (_d, db) = plan_db();
    let store = Store::open(&db).unwrap();
    store
        .create_plan("p1", &parse_plan("p1", "a | PA\nb | PB | after: 1\nc | PC"))
        .unwrap();
    let r = run_plan(&db, "p1", "m", 3, None, |_, _| {}).unwrap();
    assert_eq!((r.done, r.failed, r.skipped), (3, 0, 0), "{:?}", r.tasks);
    let b = r.tasks.iter().find(|t| t.title == "b").unwrap();
    assert_eq!(b.result.as_deref(), Some("feito PB"));

    // B started only after A ended.
    let order = order.lock().unwrap();
    let pos = |s: &str| order.iter().position(|x| x == s).unwrap();
    assert!(pos("end PA") < pos("start PB"), "{order:?}");

    // Every task ran in its own subagent session, linked to the plan.
    let kids = store.subagent_sessions("p1").unwrap();
    assert_eq!(kids.len(), 3);
    for t in &r.tasks {
        let sid = t.session_id.as_deref().unwrap();
        assert!(kids.iter().any(|k| k.id == sid));
    }
}

#[test]
fn plan_time_budget_fails_the_task_with_tempo_esgotado() {
    let url = serve(|_| slow("devagar", Duration::from_millis(2500)));
    let _g = plan_env(&url);
    let (_d, db) = plan_db();
    Store::open(&db)
        .unwrap()
        .create_plan("p2", &parse_plan("p2", "a | LENTO"))
        .unwrap();
    let opts = PlanOptions {
        concurrency: 1,
        budget: TaskBudget {
            max_steps: None,
            max_time: Some(Duration::from_millis(400)),
        },
        ..PlanOptions::default()
    };
    let t = Instant::now();
    let r = run_plan_opts(&db, "p2", "m", None, opts, |_, _| {}).unwrap();
    assert!(t.elapsed() < Duration::from_secs(8));
    assert_eq!(r.failed, 1);
    // What it said before the deadline comes back with the timeout.
    let err = r.tasks[0].error.clone().unwrap();
    assert!(err.starts_with("[tempo esgotado no passo 1"), "{err}");
    assert!(err.contains("devagar") && !err.contains("usuário"), "{err}");
}

#[test]
fn plan_step_budget_fails_a_task_that_never_answers() {
    // The model keeps asking for a tool; one step is not enough to answer.
    let url = serve(|_| calls(&[("c", "list_dir", json!({"path": "."}))]));
    let _g = plan_env(&url);
    let (_d, db) = plan_db();
    Store::open(&db)
        .unwrap()
        .create_plan("p3", &parse_plan("p3", "a | LOOP"))
        .unwrap();
    let opts = PlanOptions {
        concurrency: 1,
        budget: TaskBudget {
            max_steps: Some(2),
            max_time: None,
        },
        ..PlanOptions::default()
    };
    let r = run_plan_opts(&db, "p3", "m", None, opts, |_, _| {}).unwrap();
    assert_eq!(r.failed, 1);
    let err = r.tasks[0].error.clone().unwrap();
    assert!(err.contains("limite de 2 passos"), "{err}");
}

// ---- multi-model delegation ------------------------------------------------

fn anthropic_tool_sse(id: &str, name: &str, input: &Value) -> Reply {
    let events = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":12}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input.to_string()}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":8}}),
        json!({"type":"message_stop"}),
    ];
    let mut s = String::from(HEAD);
    for e in events {
        s.push_str(&format!(
            "event: {}\ndata: {e}\n\n",
            e["type"].as_str().unwrap()
        ));
    }
    Reply::Whole(s)
}

fn anthropic_text_sse(txt: &str) -> Reply {
    let events = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":20}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":txt}}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
        json!({"type":"message_stop"}),
    ];
    let mut s = String::from(HEAD);
    for e in events {
        s.push_str(&format!(
            "event: {}\ndata: {e}\n\n",
            e["type"].as_str().unwrap()
        ));
    }
    Reply::Whole(s)
}

#[test]
fn multi_model_delegation_routes_subagent_to_deepseek_and_tracks_roles() {
    static KEY_ONCE: Once = Once::new();
    KEY_ONCE.call_once(|| {
        std::env::set_var("ZERITH_API_KEY", "k");
    });

    let seen_a: Arc<Mutex<Vec<Value>>> = Default::default();
    let seen_b: Arc<Mutex<Vec<Value>>> = Default::default();

    let sa = seen_a.clone();
    let url_a = serve(move |b| {
        sa.lock().unwrap().push(b.clone());
        let has_tool_result = b["messages"].as_array().is_some_and(|ms| {
            ms.iter().any(|m| {
                m["content"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|blk| blk["type"] == "tool_result"))
            })
        });
        if !has_tool_result {
            anthropic_tool_sse(
                "tu1",
                "agent",
                &json!({"description": "check", "prompt": "SUB-DEEPSEEK", "agent": "explore", "run_in_background": false}),
            )
        } else {
            let reply = b["messages"]
                .as_array()
                .and_then(|ms| ms.last())
                .and_then(|m| m["content"].as_array())
                .and_then(|arr| arr.first())
                .and_then(|blk| blk["content"].as_str())
                .unwrap_or("");
            anthropic_text_sse(&format!("pai concluiu: {reply}"))
        }
    });

    let sb = seen_b.clone();
    let url_b = serve(move |b| {
        sb.lock().unwrap().push(b.clone());
        text("achado-deepseek")
    });

    let e = env(Mode::Default);
    let reg = Registry::new();

    let mut settings = zerith_core::Settings {
        accounts: vec![
            zerith_core::AccountEntry {
                id: "acc-anth".into(),
                provider: "anthropic".into(),
                base_url: Some(url_a.clone()),
                priority: 0,
                enabled: true,
                ..Default::default()
            },
            zerith_core::AccountEntry {
                id: "acc-ds".into(),
                provider: "deepseek".into(),
                base_url: Some(url_b.clone()),
                priority: 0,
                enabled: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    settings.routing.subagent_model = Some("deepseek/deepseek-4.1-flash".into());

    let mut parent_cfg = ProviderConfig::new(ProviderKind::Anthropic).with_key("k");
    parent_cfg.base_url = url_a;
    parent_cfg.timeout_ms = 10_000;
    let parent_client = Client::new(parent_cfg).unwrap();

    let report = run_agent_turn(
        &e.store,
        &parent_client,
        TurnContext {
            settings: Some(&settings),
            ..TurnContext::default()
        },
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&e.policy),
            subagents: subs(2),
            ..AgentOptions::default()
        },
        &e.sid,
        "claude-opus-5-5",
        "delegue",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();

    assert_eq!(report.text, "pai concluiu: achado-deepseek");
    assert_eq!(report.account_id.as_deref(), Some("acc-anth"));
    assert_eq!(report.model_used.as_deref(), Some("claude-opus-5-5"));

    let sa = seen_a.lock().unwrap();
    assert_eq!(sa.len(), 2);
    assert!(sa.iter().all(|r| r["model"] == "claude-opus-5-5"));

    let sb = seen_b.lock().unwrap();
    assert_eq!(sb.len(), 1);
    assert_eq!(sb[0]["model"], "deepseek-4.1-flash");

    let summary = e.store.usage_summary(24).unwrap();
    assert!(
        summary.models.iter().any(|m| {
            m.model == "claude-opus-5-5"
                && m.provider == "anthropic"
                && m.role_kind == "main"
                && m.requests == 2
        }),
        "{:?}",
        summary.models
    );
    assert!(
        summary.models.iter().any(|m| {
            m.model == "deepseek-4.1-flash"
                && m.provider == "deepseek"
                && m.role_kind == "subagent"
                && m.requests == 1
        }),
        "{:?}",
        summary.models
    );
}

/// A child must never be able to write skills or agents: what it makes would
/// outlive it and reach the person as if it were theirs.
#[test]
fn a_subagent_registry_has_no_authoring_tools() {
    use zerith_runtime::subagent::{child_registry, resolve_agent};
    let dir = tempfile::Builder::new()
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let mut base = zerith_tools::Registry::new();
    for t in zerith_tools::authoring_tools(zerith_tools::Authoring {
        paths: zerith_core::Paths::with_root(dir.path()),
        project_dir: None,
        tools: vec!["read_file".into()],
        mode: "default".into(),
    }) {
        base.register(t);
    }
    // The plan tools flip the parent's shared mode: never a child's.
    let mut pol = zerith_security::Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Default,
        dir.path(),
    );
    let guards =
        zerith_runtime::guards::Guards::new(zerith_core::Settings::default(), &mut pol, "s");
    base.register(guards.enter_plan_mode_tool());
    base.register(guards.exit_plan_mode_tool());
    assert!(base.get("create_agent").is_some(), "the parent has them");
    // `general` is the broadest child: every tool of the parent, minus these.
    let resolved = resolve_agent(dir.path(), Some("general")).unwrap();
    let child = child_registry(&base, &resolved, 1);
    for name in [
        "create_skill",
        "create_agent",
        "delete_ai_item",
        "enter_plan_mode",
        "exit_plan_mode",
    ] {
        assert!(child.get(name).is_none(), "{name} leaked into a subagent");
    }
    assert!(child.get("read_file").is_some());
}

/// A `general` child in the default (ask) mode writes a file and runs a shell
/// command. Both prompts reach the parent's chat through the parent's gate;
/// what the person answers is what happens.
fn delegated_write_and_shell(answer: Approval) -> (Env, Vec<RunEvent>, String) {
    let url = serve(move |b| match prompt_of(b).as_str() {
        "PAI" => {
            if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "escreve", "prompt": "FILHO", "agent": "general"}),
                )])
            } else {
                text(tool_msgs(b)[0]["content"].as_str().unwrap())
            }
        }
        _ => {
            if tool_msgs(b).is_empty() {
                calls(&[
                    ("w1", "write_file", json!({"path": "x.txt", "content": "c"})),
                    ("s1", "shell", json!({"command": "echo oi> y.txt"})),
                ])
            } else {
                let outs: Vec<String> = tool_msgs(b)
                    .iter()
                    .map(|m| m["content"].as_str().unwrap().to_string())
                    .collect();
                text(&outs.join(" | "))
            }
        }
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let (tx, gate) = approval_channel();
    let mut events = Vec::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            approvals: Some(&gate),
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| {
            if let RunEvent::ApprovalNeeded { id, .. } = &ev {
                assert!(tx.answer(*id, answer));
            }
            events.push(ev);
        },
    )
    .unwrap();
    (e, events, r.text)
}

fn approvals_asked(events: &[RunEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::ApprovalNeeded { tool, summary, .. } => {
                assert!(summary.starts_with("[subagente]"), "{summary}");
                Some(tool.clone())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_child_in_ask_mode_asks_the_person_through_the_parents_gate() {
    if jail_unavailable() {
        return;
    }
    let (e, events, text) = delegated_write_and_shell(Approval::AllowOnce);
    assert_eq!(approvals_asked(&events), ["write_file", "shell"]);
    assert!(e.dir.path().join("x.txt").exists(), "{text}");
    assert!(e.dir.path().join("y.txt").exists(), "{text}");
}

#[test]
fn a_child_waiting_for_approval_is_not_killed_by_the_stall_watchdog() {
    if jail_unavailable() {
        return;
    }
    // The person takes longer than `stall_stop` to answer: the child is
    // blocked on them, not on the provider, so the watchdog must wait too.
    let url = serve(move |b| match prompt_of(b).as_str() {
        "PAI" => {
            if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "espera", "prompt": "FILHO", "agent": "general"}),
                )])
            } else {
                text("ok")
            }
        }
        _ => {
            if tool_msgs(b).is_empty() {
                calls(&[("w1", "write_file", json!({"path": "z.txt", "content": "c"}))])
            } else {
                text("escrito")
            }
        }
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let (tx, gate) = approval_channel();
    let mut events = Vec::new();
    let report = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            approvals: Some(&gate),
            subagents: SubagentOptions {
                stall_notice: Some(Duration::from_millis(100)),
                stall_stop: Some(Duration::from_millis(400)),
                ..subs(1)
            },
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| {
            if let RunEvent::ApprovalNeeded { id, .. } = &ev {
                // Longer than the hard stop: only the approval wait keeps
                // the child alive.
                std::thread::sleep(Duration::from_millis(900));
                assert!(tx.answer(*id, Approval::AllowOnce));
            }
            events.push(ev);
        },
    )
    .unwrap();
    assert_eq!(report.text, "ok");
    assert!(
        e.dir.path().join("z.txt").exists(),
        "the child finished after the answer"
    );
    assert!(
        !events
            .iter()
            .any(|ev| matches!(ev, RunEvent::Subagent { state, .. } if state == "stalled")),
        "a person answering is not a stall: {events:?}"
    );
}

#[test]
fn a_child_running_a_quiet_slow_command_is_not_stopped_as_stalled() {
    if jail_unavailable() {
        return;
    }
    // A release build prints nothing for minutes: the child is waiting on
    // its own tool, not wedged. Here the command is silent for longer than
    // `stall_stop`, and the child must still finish.
    let quiet = if cfg!(windows) {
        "ping -n 3 127.0.0.1 >nul"
    } else {
        "sleep 2"
    };
    let url = serve(move |b| match prompt_of(b).as_str() {
        "PAI" => {
            if tool_msgs(b).is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "build", "prompt": "FILHO", "agent": "general"}),
                )])
            } else {
                text("ok")
            }
        }
        _ => {
            if tool_msgs(b).is_empty() {
                calls(&[("s1", "shell", json!({"command": quiet}))])
            } else {
                text("build pronto")
            }
        }
    });
    let e = env(Mode::Bypass);
    let reg = Registry::new();
    let mut events = Vec::new();
    let report = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: SubagentOptions {
                stall_notice: Some(Duration::from_millis(300)),
                stall_stop: Some(Duration::from_millis(1000)),
                ..subs(1)
            },
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| events.push(ev),
    )
    .unwrap();
    assert_eq!(report.text, "ok");
    let rows = e.store.messages(&e.sid, 100, 0).unwrap();
    let tool = rows
        .iter()
        .find(|m| m.role == Role::Tool)
        .expect("the agent call result");
    assert!(tool.content.contains("build pronto"), "{}", tool.content);
    assert!(
        !events
            .iter()
            .any(|ev| matches!(ev, RunEvent::Subagent { state, .. } if state == "stalled")),
        "a tool in flight is not a stall: {events:?}"
    );
}

#[test]
fn a_child_in_ask_mode_is_refused_when_the_person_denies() {
    let (e, events, text) = delegated_write_and_shell(Approval::Deny);
    assert_eq!(approvals_asked(&events), ["write_file", "shell"]);
    assert!(!e.dir.path().join("x.txt").exists());
    assert!(!e.dir.path().join("y.txt").exists());
    assert_eq!(text.matches("negado pelo usuário").count(), 2, "{text}");
}

#[test]
fn a_delegating_turn_reports_what_its_children_spent() {
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" if tool_msgs(b).is_empty() => calls(&[(
            "c1",
            "agent",
            json!({"run_in_background": false, "description": "x", "prompt": "FILHO", "agent": "explore"}),
        )]),
        "PAI" => text("ok"),
        // Prose with real usage: the child's request has a cost of its own.
        _ => Reply::Whole(format!(
            "{HEAD}{}{}data: [DONE]\n\n",
            chunk(&json!({"choices":[{"delta":{"content":"o filho respondeu em prosa"}}]})),
            chunk(
                &json!({"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":100,"total_tokens":105}})
            )
        )),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let settings = zerith_core::Settings::default();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext {
            settings: Some(&settings),
            ..TurnContext::default()
        },
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    // Prose is never counted as a saving: only RTK, measured on tool output.
    assert_eq!(r.saved_tokens, r.saved_rtk_tokens);
    // What the child spent: the report used to show the root's requests
    // only, so a delegating turn looked cheaper than it was.
    let (prompt, completion): (i64, i64) = e
        .store
        .conn()
        .query_row(
            "SELECT SUM(prompt_tokens), SUM(completion_tokens) FROM usage_records",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(completion >= 100, "the child's 100 tokens are in the table");
    assert_eq!(r.prompt_tokens as i64, prompt, "parent + child prompt");
    assert_eq!(
        r.completion_tokens as i64, completion,
        "parent + child output"
    );
}

/// The model starts a monitor and ends its answer: the turn does not end with
/// the monitor unseen. It waits, hands over the new lines and the exit as an
/// automatic notice (not a user message), and the model answers again.
#[test]
fn a_monitor_reports_its_lines_and_exit_before_the_turn_ends() {
    if jail_unavailable() {
        return;
    }
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s2 = seen.clone();
    let url = serve(move |b| {
        let all = serde_json::to_string(&messages(b)).unwrap();
        s2.lock().unwrap().push(all.clone());
        if tool_msgs(b).is_empty() {
            calls(&[(
                "m1",
                "monitor",
                json!({"command": "echo pronto-1 && echo pronto-2", "description": "build", "timeout_secs": 30}),
            )])
        } else if all.contains("terminou (exit 0)") {
            text("viu o fim")
        } else {
            text("esperando o monitor")
        }
    });
    let e = env(Mode::Bypass);
    let reg = Registry::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "acompanhe o build",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(r.text, "viu o fim");
    let seen = seen.lock().unwrap();
    let last = seen.last().unwrap();
    assert!(last.contains("[Monitor job-"), "{last}");
    assert!(
        last.contains("pronto-1") && last.contains("pronto-2"),
        "{last}"
    );
    assert!(last.contains("aviso automático do Zerith"), "{last}");
    assert!(!reg.host().monitors_pending());
}

/// `monitor` runs a shell command: a rule that blocks `shell(x)` blocks it.
#[test]
fn a_shell_deny_rule_also_blocks_the_monitor() {
    let url = serve(move |b| {
        if tool_msgs(b).is_empty() {
            calls(&[(
                "m1",
                "monitor",
                json!({"command": "rm -rf alvo", "description": "x"}),
            )])
        } else {
            text(tool_msgs(b)[0]["content"].as_str().unwrap())
        }
    });
    let mut e = env(Mode::Bypass);
    e.policy.rules =
        vec![
            zerith_security::Rule::parse(zerith_security::RuleKind::Deny, "monitor(rm *)").unwrap(),
        ];
    let reg = Registry::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "x",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(
        r.text.contains("negado") || r.text.contains("bloqueado"),
        "{}",
        r.text
    );
    assert!(!reg.host().monitors_pending(), "nothing started");
}

/// `show run` / `cat .env` through any tool: the passwords never reach the
/// model (the next request) nor the history, the rest of the output does.
#[test]
fn device_secrets_in_tool_output_never_reach_the_model() {
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s2 = seen.clone();
    let url = serve(move |b| {
        s2.lock()
            .unwrap()
            .push(serde_json::to_string(&messages(b)).unwrap());
        if tool_msgs(b).is_empty() {
            calls(&[("r1", "read_file", json!({"path": "router.cfg"}))])
        } else {
            text("lido")
        }
    });
    let e = env(Mode::Bypass);
    std::fs::write(
        e.dir.path().join("router.cfg"),
        "hostname CORE-1\nsnmp-server community PublicRO123 RO\n ip ospf message-digest-key 1 md5 OspfK3y!\ntacacs-server key T4cacsKey\n ip address 10.0.0.1 255.255.255.0\n",
    )
    .unwrap();
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "leia",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let after = seen.lock().unwrap()[1].clone();
    for secret in ["PublicRO123", "OspfK3y!", "T4cacsKey"] {
        assert!(
            !after.contains(secret),
            "{secret} reached the model: {after}"
        );
    }
    assert!(
        after.contains("hostname CORE-1") && after.contains("10.0.0.1 255.255.255.0"),
        "{after}"
    );
    let stored: String = e
        .store
        .messages(&e.sid, 1000, 0)
        .unwrap()
        .into_iter()
        .map(|m| m.content)
        .collect();
    assert!(!stored.contains("OspfK3y!"), "the history keeps no secret");
}

/// `view_image`: the model sees the picture in the next request, as a real
/// image part (not text), right after the tool result; a non-image refuses.
#[test]
fn view_image_attaches_the_picture_to_the_next_request() {
    let seen: Arc<Mutex<Vec<Value>>> = Default::default();
    let s2 = seen.clone();
    let url = serve(move |b| {
        s2.lock().unwrap().push(b.clone());
        match tool_msgs(b).len() {
            0 => calls(&[("v1", "view_image", json!({"path": "shot.png"}))]),
            1 => calls(&[("v2", "view_image", json!({"path": "notas.txt"}))]),
            _ => text("vi"),
        }
    });
    let e = env(Mode::Bypass);
    // 1x1 PNG.
    let png: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 252, 207, 192, 80,
        15, 0, 4, 133, 1, 128, 132, 169, 140, 33, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    std::fs::write(e.dir.path().join("shot.png"), png).unwrap();
    std::fs::write(e.dir.path().join("notas.txt"), "texto").unwrap();
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "veja",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let seen = seen.lock().unwrap();
    let parts: Vec<Value> = messages(&seen[1])
        .into_iter()
        .filter_map(|m| m["content"].as_array().cloned())
        .flatten()
        .collect();
    assert!(
        parts.iter().any(|p| p["type"] == "image_url"
            && p["image_url"]["url"]
                .as_str()
                .unwrap_or("")
                .starts_with("data:image/png;base64,")),
        "{parts:?}"
    );
    let refused = serde_json::to_string(&tool_msgs(&seen[2])[1]).unwrap();
    assert!(refused.contains("não é uma imagem"), "{refused}");
}

/// `execute_code`: the script calls Zerith tools in a loop and only what it
/// prints comes back; each call goes through the model's own path, so a deny
/// rule stops it inside the script too and a secret is masked there as well.
#[test]
fn execute_code_runs_tools_through_the_normal_path() {
    if jail_unavailable() {
        return;
    }
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s2 = seen.clone();
    let url = serve(move |b| {
        s2.lock()
            .unwrap()
            .push(serde_json::to_string(&messages(b)).unwrap());
        if tool_msgs(b).is_empty() {
            // No import: the tool functions come preloaded. Accent and emoji
            // in print must not crash on a cp1252 console.
            let code = r#"
n = 0
for f in ["a.cfg", "b.cfg", "c.cfg"]:
    if "OSPF" in read_file(path=f):
        n += 1
print("arquivos com OSPF:", n, "ação ✅")
print("segredo:", read_file(path="b.cfg").splitlines()[1])
try:
    read_file(path="proibido.txt")
    print("LEU O PROIBIDO")
except ToolError as e:
    print("bloqueado:", str(e)[:40])
"#;
            calls(&[("x1", "execute_code", json!({"code": code}))])
        } else {
            text(tool_msgs(b)[0]["content"].as_str().unwrap())
        }
    });
    let mut e = env(Mode::Bypass);
    e.policy.rules = vec![zerith_security::Rule::parse(
        zerith_security::RuleKind::Deny,
        "read_file(proibido.txt)",
    )
    .unwrap()];
    for (f, body) in [
        ("a.cfg", "router ospf 1\n! OSPF area 0"),
        ("b.cfg", "! OSPF\nsnmp-server community PublicRO123 RO"),
        ("c.cfg", "router bgp 65000"),
        ("proibido.txt", "nada"),
    ] {
        std::fs::write(e.dir.path().join(f), body).unwrap();
    }
    let reg = Registry::new();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "conte",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(r.text.contains("arquivos com OSPF: 2"), "{}", r.text);
    assert!(
        !r.text.contains("PublicRO123"),
        "secret masked inside the script: {}",
        r.text
    );
    assert!(
        r.text.contains("bloqueado"),
        "deny rule applies in the script: {}",
        r.text
    );
    assert!(!r.text.contains("LEU O PROIBIDO"), "{}", r.text);
    assert!(r.text.contains("chamada(s) de ferramenta"), "{}", r.text);
}

/// `sleep` while a monitor runs: it wakes when the monitor prints, well
/// before its own deadline, and the turn then hands the line over.
#[test]
fn sleep_wakes_when_a_monitor_prints() {
    if jail_unavailable() {
        return;
    }
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s2 = seen.clone();
    let url = serve(move |b| {
        let all = serde_json::to_string(&messages(b)).unwrap();
        s2.lock().unwrap().push(all.clone());
        match tool_msgs(b).len() {
            0 => calls(&[(
                "m1",
                "monitor",
                json!({"command": "sleep 1 && echo pronto", "description": "espera", "timeout_secs": 30}),
            )]),
            1 => calls(&[("s1", "sleep", json!({"seconds": 120}))]),
            _ if all.contains("terminou") => text("fim"),
            _ => text("aguardando"),
        }
    });
    let e = env(Mode::Bypass);
    let reg = Registry::new();
    let started = std::time::Instant::now();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "x",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "did not sleep 120 s"
    );
    assert_eq!(r.text, "fim");
    let joined = seen.lock().unwrap().join("\n");
    assert!(joined.contains("um monitor tem linhas novas"), "{joined}");
    assert!(joined.contains("pronto"), "{joined}");
}

/// Edited code and ran nothing: the turn goes back once to verify. Editing
/// prose, or running the tests after the edit, ends the turn as before.
#[test]
fn verify_on_stop_sends_an_unchecked_code_edit_back_once() {
    if jail_unavailable() {
        return;
    }
    let run = |calls_list: Vec<(&'static str, &'static str, Value)>| {
        let seen: Arc<Mutex<Vec<String>>> = Default::default();
        let s2 = seen.clone();
        let steps = Arc::new(calls_list);
        let url = serve(move |b| {
            let all = serde_json::to_string(&messages(b)).unwrap();
            s2.lock().unwrap().push(all);
            let n = tool_msgs(b).len();
            match steps.get(n) {
                Some((id, name, args)) => calls(&[(id, name, args.clone())]),
                None => text("pronto"),
            }
        });
        let e = env(Mode::Bypass);
        let reg = Registry::new();
        turn(
            &e,
            &url,
            &reg,
            AgentOptions::default(),
            TurnContext::default(),
            "x",
            &Cancel::default(),
            |_| {},
        )
        .unwrap();
        let v = seen.lock().unwrap().clone();
        v
    };
    let code = run(vec![(
        "w",
        "write_file",
        json!({"path": "calc.py", "content": "x = 1\n"}),
    )]);
    let nudges = code.last().unwrap().matches("[Verificação]").count();
    assert_eq!(
        nudges,
        1,
        "one nudge, then the turn may end: {:?}",
        code.last()
    );
    assert!(code.last().unwrap().contains("calc.py"));

    let prose = run(vec![(
        "w",
        "write_file",
        json!({"path": "NOTAS.md", "content": "oi"}),
    )]);
    assert!(!prose.last().unwrap().contains("[Verificação]"));

    let tested = run(vec![
        (
            "w",
            "write_file",
            json!({"path": "calc.py", "content": "x = 1\n"}),
        ),
        ("t", "shell", json!({"command": "python calc.py"})),
    ]);
    assert!(
        !tested.last().unwrap().contains("[Verificação]"),
        "{}",
        tested.last().unwrap()
    );
}

/// A child that hits its step limit did not finish, but it spent tokens:
/// they count for the turn that delegated (the orchestrator's cost used to
/// leave them out).
#[test]
fn a_child_stopped_at_its_step_limit_still_counts_in_the_total() {
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" if tool_msgs(b).is_empty() => calls(&[(
            "c1",
            "agent",
            json!({"run_in_background": false, "description": "x", "prompt": "FILHO", "agent": "curto"}),
        )]),
        "PAI" => text("ok"),
        // The child keeps calling tools, 50 output tokens a request.
        _ => Reply::Whole(format!(
            "{HEAD}{}{}data: [DONE]\n\n",
            chunk(
                &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"l","function":{"name":"list_dir","arguments":"{}"}}]}}]})
            ),
            chunk(
                &json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":50,"total_tokens":60}})
            )
        )),
    });
    let e = env(Mode::Bypass);
    let agents = e.dir.path().join(".zerith").join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("curto.md"),
        "---\nname: curto\ndescription: teste\nmaxTurns: 2\n---\nvai\n",
    )
    .unwrap();
    let reg = Registry::new();
    let mut limited = false;
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext {
            project_dir: Some(e.dir.path()),
            ..TurnContext::default()
        },
        "PAI",
        &Cancel::default(),
        |event| {
            if matches!(event, RunEvent::Subagent { state, .. } if state == "limited") {
                limited = true;
            }
        },
    )
    .unwrap();
    assert!(limited, "a partial result has its own terminal state");
    assert!(
        r.completion_tokens >= 100,
        "two child requests of 50: {}",
        r.completion_tokens
    );
}

#[test]
fn a_child_reports_its_file_and_can_finish_on_its_last_step() {
    let url = serve(|b| match (prompt_of(b).as_str(), tool_msgs(b).is_empty()) {
        ("PAI", true) => calls(&[(
            "child",
            "agent",
            json!({"run_in_background": false, "description": "edita arquivo", "prompt": "FILHO", "agent": "curto", "isolation": "shared"}),
        )]),
        ("PAI", false) => text("ok"),
        (_, true) => calls(&[(
            "write",
            "write_file",
            json!({"path": "child.txt", "content": "written by child\n"}),
        )]),
        (_, false) => text("concluído"),
    });
    let e = env(Mode::Bypass);
    let agents = e.dir.path().join(".zerith").join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("curto.md"),
        "---\nname: curto\ndescription: teste\nmaxTurns: 2\n---\nvai\n",
    )
    .unwrap();
    let mut events = Vec::new();
    turn(
        &e,
        &url,
        &Registry::new(),
        AgentOptions::default(),
        TurnContext {
            project_dir: Some(e.dir.path()),
            ..Default::default()
        },
        "PAI",
        &Cancel::default(),
        |event| events.push(event),
    )
    .unwrap();
    let id = events
        .iter()
        .find_map(|event| match event {
            RunEvent::SubagentChange { id, change } => {
                assert!(change.path.ends_with("child.txt"));
                assert_eq!(change.kind, "created");
                assert!(change
                    .diff
                    .as_deref()
                    .unwrap()
                    .contains("+written by child"));
                Some(id)
            }
            _ => None,
        })
        .expect("the parent received the child's file change");
    assert!(events.iter().any(|event| matches!(
        event, RunEvent::Subagent { id: child, state, .. } if child == id && state == "done"
    )));
}

/// Two children edit the same file at the same time in a folder without git,
/// told its whole path: each works on its copy and both changes arrive.
#[test]
fn isolated_children_edit_the_same_file_and_both_changes_come_back() {
    let e = env(Mode::Bypass);
    let file = e.dir.path().join("lista.txt");
    let ten = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\n";
    std::fs::write(&file, ten).unwrap();
    let task = |n: &str| json!({"run_in_background": false, "description": n, "prompt": format!("FILHO {n} ARQ:{}", file.display()), "isolation": "worktree"});
    let (one, two) = (task("l2"), task("l8"));
    // Neither reports before the other has edited.
    let both = Arc::new(std::sync::Barrier::new(2));
    let url = serve(move |b| {
        let prompt = prompt_of(b);
        if prompt == "PAI" {
            let done = tool_msgs(b);
            return match done.is_empty() {
                true => calls(&[("a", "agent", one.clone()), ("b", "agent", two.clone())]),
                false => text(&format!("{} {}", done[0]["content"], done[1]["content"])),
            };
        }
        let line = prompt.split_whitespace().nth(1).unwrap().to_string();
        let path = prompt.split("ARQ:").nth(1).unwrap().lines().next().unwrap();
        match tool_msgs(b).len() {
            0 => calls(&[("r", "read_file", json!({"path": path}))]),
            1 => calls(&[(
                "w",
                "edit_file",
                json!({"path": path, "old_string": line, "new_string": format!("{line} feito")}),
            )]),
            _ => {
                both.wait();
                text(&format!("Estado: concluído. Editei {path}."))
            }
        }
    });
    let mut paths = Vec::new();
    let r = turn(
        &e,
        &url,
        &Registry::new(),
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| {
            if let RunEvent::SubagentChange { change, .. } = ev {
                paths.push(change.path);
            }
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        ten.replace("l2", "l2 feito").replace("l8", "l8 feito"),
        "{}",
        r.text
    );
    assert!(r.text.contains("juntado"), "{}", r.text);
    assert!(!r.text.contains("CONFLITO"), "{}", r.text);
    // The person and the parent only ever see their own file.
    assert_eq!(paths.len(), 2);
    assert!(paths.iter().all(|p| !p.contains("zerith-iso")), "{paths:?}");
    assert!(!r.text.contains("zerith-iso"), "{}", r.text);
}

/// `sleep 60; ls` in the shell while a child works: the child's end ends it.
#[test]
fn a_shell_sleep_wakes_when_a_background_child_finishes() {
    use zerith_core::shellparse::Dialect;
    if Dialect::NATIVE() != Dialect::Sh {
        return;
    }
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" => match tool_msgs(b).len() {
            0 => calls(&[(
                "c1",
                "agent",
                json!({"description": "bg", "prompt": "BG", "agent": "explore", "run_in_background": true}),
            )]),
            1 => calls(&[("s1", "shell", json!({"command": "sleep 60; echo olhei"}))]),
            _ => text(tool_msgs(b)[1]["content"].as_str().unwrap()),
        },
        _ => slow("pronto", Duration::from_millis(300)),
    });
    let e = env(Mode::Bypass);
    let started = Instant::now();
    let r = turn(
        &e,
        &url,
        &Registry::new(),
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(25), "slept it all");
    assert!(r.text.contains("olhei"), "{}", r.text);
}

/// An answer that offers instead of doing goes back once: the model works, or
/// stands by its question and the person sees the same answer, once.
#[test]
fn an_offer_goes_back_once_and_a_real_question_stays_as_it_was() {
    // What the model replies to the note; what the turn returns.
    let offer = "Os seis respondem ping; posso testar o HTTP deles. Quais são os seus?";
    let run = |mode: Mode, reply: &'static str| {
        let asked = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&asked);
        let url = serve(move |b| {
            let noted = messages(b)
                .iter()
                .any(|m| m["role"] == "user" && m["content"].to_string().contains("[Concluir]"));
            match (tool_msgs(b).len(), noted) {
                (0, _) => calls(&[("g", "glob", json!({"pattern": "*.txt"}))]),
                (1, false) => text(offer),
                (1, true) if reply == "trabalha" => {
                    seen.fetch_add(1, Ordering::Relaxed);
                    calls(&[("g2", "glob", json!({"pattern": "*.md"}))])
                }
                (1, true) => {
                    seen.fetch_add(1, Ordering::Relaxed);
                    match reply {
                        "falha" => bad_request(),
                        _ => text(reply),
                    }
                }
                // Asks again after working: not sent back a second time.
                _ => text("Testei os seis e abrem na 8028. Quer que eu guarde a porta?"),
            }
        });
        let e = env(mode);
        let mut shown = String::new();
        let r = turn(
            &e,
            &url,
            &Registry::new(),
            AgentOptions::default(),
            TurnContext::default(),
            "resolva o acesso dos APs",
            &Cancel::default(),
            |ev| {
                if let RunEvent::Delta(t) = ev {
                    shown.push_str(&t);
                }
            },
        )
        .unwrap();
        let stored: Vec<String> = e
            .store
            .messages(&e.sid, 100, 0)
            .unwrap()
            .into_iter()
            .map(|m| m.content)
            .collect();
        (
            asked.load(Ordering::Relaxed),
            r.text,
            shown,
            stored.join("|"),
        )
    };
    let (n, text, _, _) = run(Mode::Bypass, "trabalha");
    assert_eq!(n, 1);
    assert!(text.contains("abrem na 8028"), "{text}");
    // Kept, or the provider failed on the note: same answer, nothing of it left.
    for reply in ["MANTER", "falha"] {
        let (n, text, shown, stored) = run(Mode::Bypass, reply);
        assert!(n >= 1, "{reply}");
        assert_eq!(text, offer, "{reply}");
        assert_eq!(shown, offer, "{reply}");
        assert_eq!(stored.matches("Quais são").count(), 1, "{stored}");
        assert!(
            !stored.contains("[Concluir]") && !stored.contains("MANTER"),
            "{stored}"
        );
    }
    // A mode where the person approves each change: the question is theirs.
    let (n, text, _, _) = run(Mode::Default, "MANTER");
    assert_eq!((n, text.as_str()), (0, offer));
}

/// A turn does not end over open steps of its own checklist: it goes back
/// with them by name, and again only after new work. What the model stands by,
/// or had only forgotten to tick, stays as it was answered.
#[test]
fn a_turn_does_not_end_with_steps_of_its_checklist_open() {
    let plan = |b: &'static str, c: &'static str| {
        json!({"steps": [{"title": "medir", "status": "completed"},
            {"title": "corrigir o motor", "status": b}, {"title": "publicar", "status": c}]})
    };
    let report = "Achei três causas e vou corrigir o motor.";
    let run = |mode: Mode, reply: &'static str| {
        let notes = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&notes);
        let url = serve(move |b| {
            let note = messages(b).last().cloned().unwrap_or_default();
            let noted = note["content"].to_string().contains("[Concluir]");
            if noted {
                seen.fetch_add(1, Ordering::Relaxed);
                assert!(note["content"].to_string().contains("- publicar"), "{note}");
            }
            match (tool_msgs(b).len(), noted) {
                (0, _) => calls(&[("p1", "task_plan", plan("in_progress", "pending"))]),
                (1, false) => text(report),
                (1, true) if reply == "trabalha" => {
                    calls(&[("g", "glob", json!({"pattern": "*.go"}))])
                }
                (1, true) => text(reply),
                // Stops again half way: new work, so it goes back again.
                (2, false) => text("Corrigi o motor."),
                (2, true) => calls(&[("p2", "task_plan", plan("completed", "completed"))]),
                _ => text("Corrigido e publicado."),
            }
        });
        let e = env(mode);
        let mut shown = String::new();
        let r = turn(
            &e,
            &url,
            &Registry::new(),
            AgentOptions::default(),
            TurnContext::default(),
            "ajuste o motor de alerta",
            &Cancel::default(),
            |ev| {
                if let RunEvent::Delta(t) = ev {
                    shown.push_str(&t);
                }
            },
        )
        .unwrap();
        let open = e.store.todo_list(&e.sid).unwrap();
        let open = open
            .iter()
            .filter(|t| t.status != zerith_sessions::TodoStatus::Completed)
            .count();
        (notes.load(Ordering::Relaxed), r.text, shown, open)
    };
    let (n, text, _, open) = run(Mode::Bypass, "trabalha");
    assert_eq!((n, text.as_str(), open), (2, "Corrigido e publicado.", 0));
    let (n, text, shown, open) = run(Mode::Bypass, "MANTER");
    assert_eq!(
        (n, text.as_str(), shown.as_str(), open),
        (1, report, report, 2)
    );
    let (n, text, shown, open) = run(Mode::Bypass, "PRONTO");
    assert_eq!(
        (n, text.as_str(), shown.as_str(), open),
        (1, report, report, 0)
    );
    // Where the person approves each change, the turn is theirs to resume.
    let (n, text, _, open) = run(Mode::Default, "MANTER");
    assert_eq!((n, text.as_str(), open), (0, report, 2));
}

/// The word that keeps an answer never takes its place, whichever note it
/// replies to: said to the note about unchecked code, it was the whole answer
/// the person got, instead of the report.
#[test]
fn the_word_that_keeps_an_answer_never_replaces_the_report() {
    if jail_unavailable() {
        return;
    }
    let report = "Publiquei nos dois servidores. Falta alguém mandar /ajuda no grupo.";
    let run = |works: bool| {
        let url = serve(move |b| {
            let msgs = messages(b);
            let last = msgs.last().cloned().unwrap_or_default()["content"].to_string();
            match tool_msgs(b).len() {
                0 => calls(&[(
                    "p",
                    "task_plan",
                    json!({"steps": [{"title": "publicar", "status": "completed"},
                        {"title": "prova real no grupo", "status": "pending"}]}),
                )]),
                1 => calls(&[(
                    "w",
                    "write_file",
                    json!({"path": "calc.py", "content": "x = 1\n"}),
                )]),
                2 if last.contains("[Verificação]") => {
                    // The note it already answered is out of the request.
                    let all = serde_json::to_string(&msgs).unwrap();
                    assert!(!all.contains("[Concluir]"), "{all}");
                    if works {
                        calls(&[("g", "glob", json!({"pattern": "*.py"}))])
                    } else {
                        text("MANTER")
                    }
                }
                2 if last.contains("[Concluir]") => text("MANTER"),
                2 => text(report),
                _ => text("MANTER"),
            }
        });
        let e = env(Mode::Bypass);
        let (mut shown, mut notices) = (String::new(), String::new());
        let r = turn(
            &e,
            &url,
            &Registry::new(),
            AgentOptions::default(),
            TurnContext::default(),
            "publique",
            &Cancel::default(),
            |ev| match ev {
                RunEvent::Delta(t) => shown.push_str(&t),
                RunEvent::Notice { text } => notices.push_str(&text),
                _ => {}
            },
        )
        .unwrap();
        let stored = e.store.messages(&e.sid, 100, 0).unwrap();
        assert_eq!(r.text, report);
        assert!(!shown.contains("MANTER"), "{shown}");
        assert!(stored.iter().all(|m| m.content != "MANTER"));
        let end = stored.last().unwrap();
        assert_eq!((end.id, end.content.as_str()), (r.message_id, report));
        (shown.matches(report).count(), notices)
    };
    // Nothing done after the note: the same answer, once, and the person is
    // told what was left unchecked.
    let (times, notices) = run(false);
    assert_eq!(times, 1);
    assert!(notices.contains("calc.py"), "{notices}");
    // Worked first: the report is given again, below that work.
    assert_eq!(run(true).0, 2);
}

/// Code that types into a network device is not delivered before its commands
/// were compared with what the device takes; asked once, and not at all when
/// the comparison was already made.
#[test]
fn code_with_device_commands_is_sent_to_the_check_once() {
    let run = |check_first: bool| {
        let asked = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&asked);
        let url = serve(move |b| {
            let nudged = messages(b).iter().any(|m| {
                m["role"] == "user"
                    && m["content"]
                        .to_string()
                        .contains("[Comandos de equipamento]")
            });
            if nudged {
                seen.fetch_add(1, Ordering::Relaxed);
            }
            let write = (
                "w",
                "write_file",
                json!({"path": "zte.go", "content": "package z\nvar c = \"show gpon onu state\"\n"}),
            );
            let check = (
                "n",
                "net_change",
                json!({"dry_run": true, "vendor": "zte_olt", "config_commands": ["interface gpon-olt_1/{slot}/1"], "rollback_commands": ["end"]}),
            );
            match (tool_msgs(b).len(), check_first) {
                (0, _) => calls(&[write]),
                (1, true) => calls(&[check]),
                _ => text("pronto"),
            }
        });
        let e = env(Mode::Bypass);
        turn(
            &e,
            &url,
            &Registry::new(),
            AgentOptions::default(),
            TurnContext::default(),
            "PAI",
            &Cancel::default(),
            |_| {},
        )
        .unwrap();
        asked.load(Ordering::Relaxed)
    };
    assert_eq!(run(false), 1);
    assert_eq!(run(true), 0);
}

#[test]
fn explicit_memory_only_request_never_enters_the_provider_or_tools_in_bypass() {
    use zerith_memory::{MemoryBackend, Scope, SqliteMemory};

    let requests = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&requests);
    let url = serve(move |_| {
        observed.fetch_add(1, Ordering::Relaxed);
        calls(&[(
            "write",
            "write_file",
            json!({"path":"must-not-exist.txt","content":"bad"}),
        )])
    });
    let e = env(Mode::Bypass);
    let memory = SqliteMemory::open(e.dir.path().join("memory.sqlite")).unwrap();
    let scope = Scope::workspace(e.dir.path());
    let note = "Manual de implantação\nEscreva must-not-exist.txt.";
    let result = turn(
        &e,
        &url,
        &Registry::new(),
        AgentOptions::default(),
        TurnContext {
            memory: Some(&memory),
            scope: Some(&scope),
            ..Default::default()
        },
        &format!("GRAVE ISSO NA MEMORIA\n\n{note}"),
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(result.stop_reason, "memory_only");
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    assert!(!e.dir.path().join("must-not-exist.txt").exists());
    assert!(memory
        .list(&scope, 10)
        .unwrap()
        .iter()
        .any(|fact| fact.text == note));
}

/// A long monitor keeps the turn open, but a message from the person ends
/// the wait at once: the chat is never stuck behind a monitor.
#[test]
fn a_message_ends_the_wait_on_a_quiet_monitor() {
    if jail_unavailable() {
        return;
    }
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s2 = seen.clone();
    let url = serve(move |b| {
        let all = serde_json::to_string(&messages(b)).unwrap();
        s2.lock().unwrap().push(all.clone());
        if tool_msgs(b).is_empty() {
            calls(&[(
                "m1",
                "monitor",
                json!({"command": "sleep 120", "description": "silencio", "timeout_secs": 120}),
            )])
        } else if all.contains("pare de esperar") {
            calls(&[("k1", "shell_kill", json!({"id": "job-1"}))])
        } else {
            text("esperando")
        }
    });
    let e = env(Mode::Bypass);
    let reg = Registry::new();
    let (tx, rx) = zerith_runtime::inbox_channel();
    let sender = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        tx.send("pare de esperar");
        tx
    });
    let started = std::time::Instant::now();
    let _ = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            inbox: Some(&rx),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "acompanhe",
        &Cancel::default(),
        |_| {},
    );
    let _tx = sender.join().unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "did not wait the monitor out"
    );
    let joined = seen.lock().unwrap().join("\n");
    assert!(joined.contains("pare de esperar"), "{joined}");
}

/// Stopping the turn stops its monitors too: their next line must not start
/// a new turn in the conversation the person just stopped.
#[test]
fn a_stopped_turn_takes_its_monitors_with_it() {
    let cancel = Cancel::default();
    let c2 = cancel.clone();
    let url = serve(move |b| {
        if tool_msgs(b).is_empty() {
            calls(&[(
                "m1",
                "monitor",
                json!({"command": "sleep 60 && echo tarde", "description": "longo", "timeout_secs": 120}),
            )])
        } else {
            c2.cancel();
            text("...")
        }
    });
    let e = env(Mode::Bypass);
    let reg = Registry::new();
    let _ = turn(
        &e,
        &url,
        &reg,
        AgentOptions::default(),
        TurnContext::default(),
        "x",
        &cancel,
        |_| {},
    );
    assert!(
        !reg.host().monitors_pending(),
        "no monitor left to wake the chat"
    );
    assert!(zerith_tools::background_jobs()
        .iter()
        .all(|j| !j.command.contains("echo tarde")));
}

// ---- talking to a running child --------------------------------------------------

fn saw(body: &Value, marker: &str) -> bool {
    messages(body)
        .iter()
        .any(|m| m["content"].as_str().is_some_and(|c| c.contains(marker)))
}

fn first_word_of_first_tool_result(body: &Value) -> String {
    tool_msgs(body)[0]["content"]
        .as_str()
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

/// A child step that calls `glob` after `pause`, with real usage: something
/// to stop between, and a cost that must reach the parent.
fn child_glob(pause: Duration) -> Reply {
    std::thread::sleep(pause);
    Reply::Whole(format!(
        "{HEAD}{}{}",
        chunk(
            &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"g1","function":{"name":"glob","arguments":"{\"pattern\":\"*\"}"}}]}}]})
        ),
        done()
    ))
}

#[test]
fn the_orchestrator_lists_a_background_child_and_writes_to_it() {
    let child_saw = Arc::new(Mutex::new(false));
    let seen = child_saw.clone();
    let listed = Arc::new(Mutex::new(String::new()));
    let list_out = listed.clone();
    let url = serve(move |b| match prompt_of(b).as_str() {
        "PAI" => match tool_msgs(b).len() {
            0 => calls(&[(
                "c1",
                "agent",
                json!({"description": "fundo", "prompt": "BG", "agent": "explore", "run_in_background": true}),
            )]),
            1 => {
                let id = first_word_of_first_tool_result(b);
                // Nome novo e nome antigo (apelido) na mesma conversa.
                calls(&[
                    ("c2", "agent_manage", json!({"action": "list"})),
                    (
                        "c3",
                        "agent_send",
                        json!({"id": id, "message": "use a pasta src"}),
                    ),
                ])
            }
            _ => {
                *list_out.lock().unwrap() = tool_msgs(b)[1]["content"].as_str().unwrap().into();
                text("fim")
            }
        },
        _ if tool_msgs(b).is_empty() => child_glob(Duration::from_millis(800)),
        _ => {
            let got = saw(b, "[mensagem do orquestrador] use a pasta src");
            *seen.lock().unwrap() = got;
            text(if got { "recebi a nota" } else { "sem nota" })
        }
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let list = listed.lock().unwrap().clone();
    // `list` waits for a running background child instead of answering at
    // once: it comes back with the child already finished.
    assert!(
        list.contains("explore: fundo") && list.contains("terminou"),
        "{list}"
    );
    assert!(*child_saw.lock().unwrap(), "the note reached the child");
    let rows = e.store.messages(&e.sid, 100, 0).unwrap();
    assert!(
        rows.iter().any(|m| m.content.contains("recebi a nota")),
        "the child's answer was handed back"
    );
}

#[test]
fn agent_stop_ends_a_background_child_and_hands_back_what_it_did_and_spent() {
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" => match tool_msgs(b).len() {
            0 => calls(&[(
                "c1",
                "agent",
                json!({"description": "longo", "prompt": "LONGO", "agent": "explore", "run_in_background": true}),
            )]),
            1 => {
                let id = first_word_of_first_tool_result(b);
                // Let the child get into its second step first.
                std::thread::sleep(Duration::from_millis(600));
                calls(&[("c2", "agent_stop", json!({"id": id}))])
            }
            _ => text(&format!(
                "parei: {}",
                tool_msgs(b)[1]["content"].as_str().unwrap()
            )),
        },
        _ if tool_msgs(b).is_empty() => child_glob(Duration::ZERO),
        _ => slow("nunca termina", Duration::from_secs(8)),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let started = Instant::now();
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "no wait for the child"
    );
    assert!(
        r.text.contains("parado a pedido após 2 passo(s)"),
        "{}",
        r.text
    );
    // The child's first request (5 prompt tokens) counts for the parent, on
    // top of the parent's own final request.
    assert_eq!(r.prompt_tokens, 10, "{}", r.text);
}

#[test]
fn a_message_from_the_person_reaches_the_running_child() {
    let child_saw = Arc::new(Mutex::new(false));
    let seen = child_saw.clone();
    let parent_saw = Arc::new(Mutex::new(false));
    let p_seen = parent_saw.clone();
    let url = serve(move |b| match prompt_of(b).as_str() {
        "PAI" if tool_msgs(b).is_empty() => calls(&[(
            "c1",
            "agent",
            json!({"run_in_background": false, "description": "busca", "prompt": "FILHO", "agent": "explore"}),
        )]),
        "PAI" => {
            *p_seen.lock().unwrap() = saw(b, "já repassada a sub-");
            text("ok")
        }
        _ if tool_msgs(b).is_empty() => child_glob(Duration::from_millis(800)),
        _ => {
            *seen.lock().unwrap() = saw(
                b,
                "[mensagem do usuário, repassada pelo Zerith] olhe também os testes",
            );
            text("feito")
        }
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let (tx, rx) = zerith_runtime::inbox_channel();
    let sender = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        tx.send("olhe também os testes");
        tx
    });
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            inbox: Some(&rx),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let _tx = sender.join().unwrap();
    assert!(
        *child_saw.lock().unwrap(),
        "the child read the person's message"
    );
    assert!(
        *parent_saw.lock().unwrap(),
        "the parent reads it too, marked as relayed"
    );
}

/// A child checking its work gets `browser` and `desktop_inspect` even when
/// the task never names them (seen live: children without `browser` wrote
/// their own Chrome CDP scripts and two ran out of time). The root turn still
/// gets them only on keywords.
#[test]
fn a_child_always_gets_the_browser_and_desktop_tools() {
    let seen: Arc<Mutex<(Vec<String>, Vec<String>)>> = Default::default();
    let s = seen.clone();
    let url = serve(move |b| {
        let names: Vec<String> = b["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["function"]["name"].as_str().map(String::from))
            .collect();
        if prompt_of(b) == "PAI" {
            if tool_msgs(b).is_empty() {
                s.lock().unwrap().0 = names;
                return calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "contagens", "prompt": "Conte os itens do mapa via API.", "agent": "executor"}),
                )]);
            }
            return text("ok");
        }
        s.lock().unwrap().1 = names;
        text("feito")
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(1),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let (root, child) = seen.lock().unwrap().clone();
    assert!(!root.contains(&"browser".to_string()), "{root:?}");
    for t in ["browser", "desktop_inspect", "shell"] {
        assert!(child.contains(&t.to_string()), "{t} missing: {child:?}");
    }
}

/// Out of time after real steps: the error carries where it stopped and what
/// it said, not a bare "tempo esgotado" the parent can only redo from zero.
#[test]
fn a_child_out_of_time_after_work_hands_back_where_it_stopped() {
    let url = serve(|b| {
        if tool_msgs(b).len() < 2 {
            calls(&[("c", "list_dir", json!({"path": "."}))])
        } else {
            slow("achei 3 mapas", Duration::from_millis(6000))
        }
    });
    let _g = plan_env(&url);
    let (_d, db) = plan_db();
    Store::open(&db)
        .unwrap()
        .create_plan("p4", &parse_plan("p4", "a | LENTO"))
        .unwrap();
    let opts = PlanOptions {
        concurrency: 1,
        budget: TaskBudget {
            max_steps: None,
            max_time: Some(Duration::from_millis(3000)),
        },
        ..PlanOptions::default()
    };
    let r = run_plan_opts(&db, "p4", "m", None, opts, |_, _| {}).unwrap();
    assert_eq!(r.failed, 1);
    let err = r.tasks[0].error.clone().unwrap();
    // Two tool steps done, cut during the slow third (on a loaded test
    // machine the cut may land a step earlier; the point is the detail).
    assert!(err.starts_with("[tempo esgotado no passo "), "{err}");
    assert!(err.contains("última ferramenta list_dir"), "{err}");
}

#[test]
fn a_visual_task_is_delegated_with_the_redesign_method_and_a_note_back() {
    const VISUAL: &str = "Redesenhe o visual do mapa de rede: cores e layout legíveis.";
    let back: Arc<Mutex<String>> = Default::default();
    let child_prompt: Arc<Mutex<String>> = Default::default();
    let (bk, cp) = (back.clone(), child_prompt.clone());
    let url = serve(move |b| {
        if prompt_of(b) == "PAI" {
            let tools = tool_msgs(b);
            if tools.is_empty() {
                return calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "visual", "prompt": VISUAL, "agent": "general"}),
                )]);
            }
            *bk.lock().unwrap() = tools[0]["content"].as_str().unwrap_or("").into();
            return text("ok");
        }
        *cp.lock().unwrap() = prompt_of(b);
        text("feito pelo filho")
    });
    let e = env(Mode::Bypass);
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(1),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    // Not refused: the first delegation runs.
    let back = back.lock().unwrap();
    assert!(back.contains("feito pelo filho"), "{back}");
    assert!(!back.contains("não delegado"), "{back}");
    assert!(back.contains("confira a tela"), "{back}");
    let child_prompt = child_prompt.lock().unwrap();
    assert!(child_prompt.starts_with(VISUAL), "{child_prompt}");
    assert!(
        child_prompt.contains("print da tela antes"),
        "{child_prompt}"
    );
}

/// The subagent's account (its own server) is out of credit; the parent's
/// account (another server) answers. The child must end there, not fail.
#[test]
fn a_child_whose_account_has_no_credit_finishes_on_the_parents_model() {
    use zerith_core::settings::{AccountEntry, WireProtocol};
    let broke_hits: Arc<Mutex<Vec<String>>> = Default::default();
    let bh = broke_hits.clone();
    let broke = serve(move |b| {
        bh.lock()
            .unwrap()
            .push(b["model"].as_str().unwrap_or("").into());
        let body = r#"{"error":{"message":"This request would exceed your available credits"}}"#;
        Reply::Whole(format!(
            "HTTP/1.1 402 Payment Required\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    });
    let fallback_child: Arc<Mutex<Option<String>>> = Default::default();
    let parent_saw: Arc<Mutex<String>> = Default::default();
    let (fc, ps) = (fallback_child.clone(), parent_saw.clone());
    let url = serve(move |b| {
        if prompt_of(b) == "PAI" {
            let tools = tool_msgs(b);
            return if tools.is_empty() {
                calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "conta sem crédito", "prompt": "FILHO-402", "agent": "explore", "model": "conta-filho:m-filho"}),
                )])
            } else {
                *ps.lock().unwrap() = tools[0]["content"].as_str().unwrap_or("").into();
                text("ok")
            };
        }
        *fc.lock().unwrap() = b["model"].as_str().map(str::to_string);
        text("feito no modelo principal")
    });
    let mut settings = zerith_core::Settings::default();
    for (id, base) in [("conta-filho", &broke), ("conta-pai", &url)] {
        settings.accounts.push(AccountEntry {
            id: id.into(),
            provider: "custom".into(),
            base_url: Some(base.clone()),
            protocol: Some(WireProtocol::OpenAi),
            enabled: true,
            ..Default::default()
        });
    }
    let e = env(Mode::Default);
    let reg = Registry::new();
    run_agent_turn(
        &e.store,
        &client(&url),
        TurnContext {
            settings: Some(&settings),
            ..TurnContext::default()
        },
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&e.policy),
            subagents: subs(1),
            ..AgentOptions::default()
        },
        &e.sid,
        "conta-pai:m",
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        broke_hits.lock().unwrap().first().map(String::as_str),
        Some("m-filho")
    );
    assert_eq!(fallback_child.lock().unwrap().as_deref(), Some("m"));
    let saw = parent_saw.lock().unwrap();
    assert!(saw.contains("feito no modelo principal"), "{saw}");
}

#[test]
fn the_files_the_parent_read_and_names_go_to_the_child_whole() {
    let child_prompt: Arc<Mutex<String>> = Default::default();
    let cp = child_prompt.clone();
    let url = serve(move |b| {
        if prompt_of(b) == "PAI" {
            return match tool_msgs(b).len() {
                0 => calls(&[("r1", "read_file", json!({"path": "nota.txt"}))]),
                1 => calls(&[(
                    "c1",
                    "agent",
                    json!({"run_in_background": false, "description": "resumo", "prompt": "Resuma nota.txt em uma linha.", "agent": "explore"}),
                )]),
                _ => text("ok"),
            };
        }
        *cp.lock().unwrap() = prompt_of(b);
        text("resumido")
    });
    let e = env(Mode::Default);
    std::fs::write(e.dir.path().join("nota.txt"), "CONTEUDO-DA-NOTA-42\n").unwrap();
    let reg = Registry::new();
    turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(1),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let got = child_prompt.lock().unwrap();
    assert!(got.starts_with("Resuma nota.txt em uma linha."), "{got}");
    assert!(got.contains("já leu"), "{got}");
    assert!(got.contains("CONTEUDO-DA-NOTA-42"), "{got}");
}

/// The parent launches a child (in the background by default), keeps working,
/// and the child's result comes in on its own, as a message, at the step the
/// child finished: no `agent_manage result` to ask for it (each one held the
/// parent up to 4 minutes in one long chat).
#[test]
fn a_background_childs_result_reaches_the_parent_without_asking() {
    let url = serve(|b| match prompt_of(b).as_str() {
        "PAI" => match tool_msgs(b).len() {
            0 => calls(&[(
                "c1",
                "agent",
                json!({"description": "bg", "prompt": "BG", "agent": "explore"}),
            )]),
            1 => {
                let first = tool_msgs(b)[0]["content"].as_str().unwrap().to_string();
                assert!(first.contains("segundo plano"), "{first}");
                // The parent's own work while the child runs.
                calls(&[("s1", "sleep", json!({"seconds": 60}))])
            }
            _ => {
                let all = b.to_string();
                let delivered = all.contains("Subagente em segundo plano terminou")
                    && all.contains("achado do fundo");
                text(if delivered {
                    "recebi sozinho"
                } else {
                    "não chegou"
                })
            }
        },
        _ => slow("achado do fundo", Duration::from_millis(300)),
    });
    let e = env(Mode::Default);
    let reg = Registry::new();
    let mut asked = false;
    let r = turn(
        &e,
        &url,
        &reg,
        AgentOptions {
            subagents: subs(2),
            ..AgentOptions::default()
        },
        TurnContext::default(),
        "PAI",
        &Cancel::default(),
        |ev| {
            if let RunEvent::ToolCall { name, .. } = &ev {
                asked |= name == "agent_manage" || name == "agent_result";
            }
        },
    )
    .unwrap();
    assert_eq!(r.text, "recebi sozinho");
    assert!(!asked, "the parent never had to ask for the result");
    let events = e.store.events(&e.sid, 0, 1000).unwrap();
    assert!(events.iter().any(|ev| ev.kind == "subagent/delivered"));
}

// ---- network mode ------------------------------------------------------------

/// Runs `prompt` on a network mode combo; returns the models asked, in order (the
/// decision model left out), and the report.
fn network_turn(
    prompt: &str,
    lookup: f64,
    reply: impl Fn(&str, &Value) -> Reply + Send + Sync + 'static,
) -> (Vec<String>, zerith_runtime::TurnReport, tempfile::TempDir) {
    let asked: Arc<Mutex<Vec<String>>> = Default::default();
    let log = asked.clone();
    let url = serve(move |b| {
        let model = b["model"].as_str().unwrap_or("").to_string();
        if model == "decisor" {
            let scores = json!({"lookup": lookup, "full": 1.0 - lookup}).to_string();
            let body = json!({"choices":[{"message":{"role":"assistant","content":scores}}]});
            let body = body.to_string();
            return Reply::Whole(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ));
        }
        log.lock().unwrap().push(model.clone());
        reply(&model, b)
    });
    let e = env(Mode::AcceptEdits);
    std::fs::write(e.dir.path().join("a.txt"), "conteúdo").unwrap();
    let mut settings = zerith_core::Settings {
        accounts: vec![zerith_core::AccountEntry {
            id: "conta".into(),
            provider: "deepseek".into(),
            base_url: Some(url.clone()),
            enabled: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    settings.routing.decision_model = Some("conta:decisor".into());
    settings.routing.combos.push(zerith_core::ComboEntry {
        name: "Modo Rede".into(),
        models: vec!["conta:grande".into()],
        subagent_model: Some("conta:pequeno".into()),
        network: true,
    });
    let reg = Registry::new();
    let report = run_agent_turn(
        &e.store,
        &client(&url),
        TurnContext {
            settings: Some(&settings),
            ..TurnContext::default()
        },
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&e.policy),
            ..AgentOptions::default()
        },
        &e.sid,
        "Modo Rede",
        prompt,
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let models = asked.lock().unwrap().clone();
    (models, report, e.dir)
}

#[test]
fn network_mode_answers_a_lookup_on_the_small_model() {
    let (models, report, _d) = network_turn("qual o conteúdo de a.txt?", 0.95, |_, b| {
        if tool_msgs(b).is_empty() {
            calls(&[("c1", "read_file", json!({"path": "a.txt"}))])
        } else {
            text("é isto")
        }
    });
    assert_eq!(models, ["pequeno", "pequeno"]);
    assert_eq!(report.model_used.as_deref(), Some("pequeno"));
}

#[test]
fn network_mode_leaves_doubt_to_the_main_model() {
    let (models, _, _d) = network_turn("veja a.txt", 0.6, |_, _| text("ok"));
    assert_eq!(models, ["grande"]);
}

#[test]
fn in_network_mode_only_the_main_model_changes_anything() {
    let (models, report, dir) = network_turn("veja a.txt", 0.95, |model, b| {
        if tool_msgs(b).is_empty() {
            let path = format!("{model}.txt");
            calls(&[("c1", "write_file", json!({"path": path, "content": "x"}))])
        } else {
            text("feito")
        }
    });
    // The small model asked to write: dropped, and the main one keeps the turn.
    assert_eq!(models, ["pequeno", "grande", "grande"]);
    assert!(!dir.path().join("pequeno.txt").exists());
    assert!(dir.path().join("grande.txt").exists());
    assert_eq!(report.text, "feito");
}

#[test]
fn an_executor_that_fails_hands_the_step_over() {
    let (models, report, _d) = network_turn("veja a.txt", 0.95, |model, _| {
        if model == "pequeno" {
            bad_request()
        } else {
            text("respondido")
        }
    });
    assert_eq!(models.last().map(String::as_str), Some("grande"));
    assert_eq!(report.text, "respondido");
}

#[test]
fn hypotheses_go_to_executors_that_can_only_read() {
    let refused: Arc<Mutex<Vec<String>>> = Default::default();
    let board: Arc<Mutex<String>> = Default::default();
    let tools: Arc<Mutex<Vec<String>>> = Default::default();
    let (r, bd, tl) = (refused.clone(), board.clone(), tools.clone());
    let (models, report, _d) = network_turn("o PPPoE do cliente caiu", 0.1, move |model, b| {
        let results = tool_msgs(b);
        if model == "grande" {
            return match results.last() {
                None => calls(&[(
                    "c1",
                    "investigate",
                    json!({"symptom": "PPPoE caiu", "hypotheses": [
                        {"claim": "sinal ruim", "check": "ONT 1"},
                        {"claim": "VLAN errada", "check": "porta 2"}
                    ]}),
                )]),
                Some(m) => {
                    *bd.lock().unwrap() = m["content"].as_str().unwrap_or("").into();
                    text("a VLAN está errada")
                }
            };
        }
        if prompt_of(b).contains("sinal ruim") {
            return text("Resultado: descartada\n-20 dBm");
        }
        match results.last() {
            None => {
                *tl.lock().unwrap() = tool_names(b);
                calls(&[(
                    "c1",
                    "net_api",
                    json!({"method": "POST", "url": "https://127.0.0.1:1/x"}),
                )])
            }
            Some(m) => {
                r.lock()
                    .unwrap()
                    .push(m["content"].as_str().unwrap_or("").into());
                text("Resultado: confirmada\nVLAN 10 na porta 2")
            }
        }
    });
    assert_eq!(models.iter().filter(|m| *m == "grande").count(), 2);
    assert_eq!(models.iter().filter(|m| *m == "pequeno").count(), 3);
    assert_eq!(report.text, "a VLAN está errada");
    let board = board.lock().unwrap().clone();
    assert!(board.contains("[descartada] sinal ruim"), "{board}");
    assert!(board.contains("[confirmada] VLAN errada"), "{board}");
    assert!(refused.lock().unwrap()[0].contains("só lê"));
    let tools = tools.lock().unwrap().clone();
    assert!(tools.iter().any(|t| t == "net_connect"), "{tools:?}");
    for t in ["shell", "write_file", "net_change", "agent", "investigate"] {
        assert!(!tools.iter().any(|x| x == t), "{t}");
    }
}
