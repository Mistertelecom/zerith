//! The tool loop against a canned HTTP server on 127.0.0.1. No network.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use zerith_providers::{Cancel, Client, Protocol, ProviderConfig, ProviderKind, RetryPolicy};
use zerith_runtime::{
    approval_channel, run_agent_turn, run_turn_cancellable, AgentOptions, Approval, RunError,
    RunEvent, TurnContext,
};
use zerith_security::{preset, Mode, Policy};
use zerith_sessions::{NewMessage, Role, SessionSource, Store};
use zerith_tools::Registry;

/// Serves `responses` in order, one per connection, and records each request
/// as (path, json body).
struct Fake {
    url: String,
    seen: Arc<Mutex<Vec<(String, Value)>>>,
}

fn serve(responses: Vec<String>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for resp in responses {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut r = BufReader::new(sock.try_clone().unwrap());
            let mut first = String::new();
            r.read_line(&mut first).unwrap();
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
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
            log.lock()
                .unwrap()
                .push((path, serde_json::from_slice(&body).unwrap_or(Value::Null)));
            let _ = sock.write_all(resp.as_bytes());
        }
    });
    Fake { url, seen }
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

fn status(code: u16, extra: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {code} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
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

/// Runs one tool turn with the built-in registry and collects its events.
fn turn(
    store: &Store,
    client: &Client,
    policy: &Policy,
    sid: &str,
    on: impl FnMut(RunEvent),
) -> zerith_runtime::Result<zerith_runtime::TurnReport> {
    let reg = Registry::new();
    let opts = AgentOptions {
        tools: Some(&reg),
        policy: Some(policy),
        ..Default::default()
    };
    run_agent_turn(
        store,
        client,
        TurnContext::default(),
        opts,
        sid,
        "m",
        "faça",
        &Cancel::default(),
        on,
    )
}

fn rows(store: &Store, sid: &str) -> Vec<(Role, String)> {
    store
        .messages(sid, 100, 0)
        .unwrap()
        .into_iter()
        .map(|m| (m.role, m.content))
        .collect()
}

/// The gauge reads the window from the usage event: the account's
/// `context_limit` when set, else the model catalog, never a name guess.
#[test]
fn the_usage_event_carries_the_turns_context_window() {
    let window_of = |model: &str, limit: Option<u32>| {
        let fake = serve(vec![text("ok")]);
        let store = Store::open_in_memory().unwrap();
        let sid = session(&store);
        let mut c = client(&fake.url, Protocol::OpenAi);
        if let Some(l) = limit {
            let mut cfg = c.config().clone();
            cfg.context_limit = Some(l);
            c = Client::new(cfg).unwrap();
        }
        let mut events = Vec::new();
        run_turn_cancellable(
            &store,
            &c,
            None,
            None,
            &sid,
            model,
            "oi",
            &Cancel::default(),
            |e| events.push(e),
        )
        .unwrap();
        events.iter().find_map(|e| match e {
            RunEvent::Usage { window, .. } => Some(*window),
            _ => None,
        })
    };
    assert_eq!(window_of("deepseek-v4.1-flash", None), Some(1_048_576));
    assert_eq!(window_of("m", Some(64_000)), Some(64_000));
}

#[test]
fn a_plain_answer_streams_and_is_stored_once() {
    let fake = serve(vec![text("olá")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let mut events = Vec::new();
    let report = run_turn_cancellable(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        None,
        None,
        &sid,
        "m",
        "oi",
        &Cancel::default(),
        |e| events.push(e),
    )
    .unwrap();
    assert_eq!(report.text, "olá");
    assert_eq!(report.prompt_tokens, 10);
    assert!(events.contains(&RunEvent::Delta("olá".into())));
    assert!(events.iter().any(|e| matches!(
        e,
        RunEvent::Usage {
            input: 10,
            output: 2,
            ..
        }
    )));
    assert_eq!(rows(&store, &sid).len(), 2);
    let req = &fake.seen.lock().unwrap()[0];
    assert_eq!(req.0, "/v1/chat/completions");
    assert!(
        req.1.get("tools").is_none(),
        "the plain turn offers no tools"
    );
}

/// A device password the person types that Zerith already masks (it came
/// from the vault or a login) reaches the model as a label it can pass to a
/// device tool, and the stored prompt keeps the label, never the value.
#[test]
fn a_typed_known_password_reaches_the_model_as_its_label() {
    let pw = "Typed9Router";
    zerith_core::secrets::remember_known(pw);
    let label = zerith_core::secrets::typed_label(pw);
    let fake = serve(vec![text("ok")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    run_turn_cancellable(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        None,
        None,
        &sid,
        "m",
        &format!("entre no switch usuario netops senha {pw} e cadastre"),
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let sent = fake.seen.lock().unwrap()[0].1["messages"].to_string();
    assert!(!sent.contains(pw), "the value reached the model");
    assert!(sent.contains(&label), "{sent}");
    let stored = &rows(&store, &sid)[0].1;
    assert_eq!(
        stored,
        &format!("entre no switch usuario netops senha {label} e cadastre")
    );
}

#[test]
fn one_tool_call_round_trips_and_history_is_paired() {
    let dir = workspace();
    std::fs::write(dir.path().join("a.txt"), "conteudo secreto").unwrap();
    let fake = serve(vec![
        calls(&[("c1", "read_file", json!({"path": "a.txt"}))]),
        text("li o arquivo"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let mut events = Vec::new();
    let report = turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        &policy,
        &sid,
        |e| events.push(e),
    )
    .unwrap();
    assert_eq!(report.text, "li o arquivo");
    assert!(events.iter().any(|e| matches!(e, RunEvent::ToolResult { ok: true, output_preview, .. } if output_preview.contains("conteudo secreto"))));
    assert!(events.contains(&RunEvent::Step { n: 2 }));

    let r = rows(&store, &sid);
    let roles: Vec<Role> = r.iter().map(|x| x.0).collect();
    assert_eq!(
        roles,
        [Role::User, Role::Assistant, Role::Tool, Role::Assistant]
    );

    let seen = fake.seen.lock().unwrap();
    assert!(seen[0].1["tools"].as_array().unwrap().len() >= 8);
    let msgs = seen[1].1["messages"].as_array().unwrap();
    let n = msgs.len();
    assert_eq!(msgs[n - 2]["tool_calls"][0]["id"], "c1");
    assert_eq!(msgs[n - 1]["role"], "tool");
    assert_eq!(msgs[n - 1]["tool_call_id"], "c1");

    // Replayed in a later turn, the pair survives the round trip through SQLite.
    let fake2 = serve(vec![text("ok")]);
    turn(
        &store,
        &client(&fake2.url, Protocol::OpenAi),
        &policy,
        &sid,
        |_| {},
    )
    .unwrap();
    let seen2 = fake2.seen.lock().unwrap();
    let replayed = seen2[0].1["messages"].as_array().unwrap();
    let tool = replayed.iter().find(|m| m["role"] == "tool").unwrap();
    assert_eq!(tool["tool_call_id"], "c1");
}

/// DeepSeek's server left the call in its own markup as text: the turn ended
/// on it and a subagent handed the markup over as its report. The call runs
/// and the markup leaves the stored answer.
#[test]
fn a_call_left_as_deepseek_markup_in_the_text_runs() {
    let dir = workspace();
    std::fs::write(dir.path().join("a.txt"), "conteudo do arquivo").unwrap();
    let markup = "Vou ler.\n\n<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"read_file\">\n<｜DSML｜ parameter name=\"path\" string=\"true\">a.txt</｜DSML｜ parameter>\n</｜DSML｜ invoke>\n</｜DSML｜ calls>";
    let fake = serve(vec![text(markup), text("li o arquivo")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let mut events = Vec::new();
    let report = turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        &policy,
        &sid,
        |e| events.push(e),
    )
    .unwrap();
    assert_eq!(report.text, "li o arquivo");
    assert!(events.iter().any(|e| matches!(e, RunEvent::ToolResult { ok: true, output_preview, .. } if output_preview.contains("conteudo do arquivo"))));
    let r = rows(&store, &sid);
    assert_eq!(r[1], (Role::Assistant, "Vou ler.".to_string()));
    assert_eq!(r[2].0, Role::Tool);
    let seen = fake.seen.lock().unwrap();
    let msgs = seen[1].1["messages"].as_array().unwrap();
    let n = msgs.len();
    assert_eq!(
        msgs[n - 2]["tool_calls"][0]["function"]["name"],
        "read_file"
    );
    assert_eq!(msgs[n - 1]["role"], "tool");
}

#[test]
fn two_tool_calls_in_one_step_both_run_and_a_tool_error_does_not_end_the_turn() {
    let dir = workspace();
    std::fs::write(dir.path().join("a.txt"), "A").unwrap();
    let fake = serve(vec![
        calls(&[
            ("c1", "read_file", json!({"path": "a.txt"})),
            ("c2", "read_file", json!({"path": "missing.txt"})),
        ]),
        text("pronto"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let mut results = Vec::new();
    turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        &policy,
        &sid,
        |e| {
            if let RunEvent::ToolResult { id, ok, .. } = e {
                results.push((id, ok));
            }
        },
    )
    .unwrap();
    assert_eq!(results, [("c1".into(), true), ("c2".into(), false)]);
    let r = rows(&store, &sid);
    assert!(r[3].1.starts_with("erro:"), "{:?}", r[3]);
    assert_eq!(r.last().unwrap().1, "pronto");
}

/// The turn's events, whether the file was written, and the logged
/// `approval/wait` payloads.
fn approval_turn(answer: Approval) -> (Vec<RunEvent>, bool, Vec<Value>) {
    let dir = workspace();
    let fake = serve(vec![
        calls(&[(
            "w",
            "write_file",
            json!({"path": "novo.txt", "content": "x"}),
        )]),
        text("fim"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let (tx, gate) = approval_channel();
    let reg = Registry::new();
    let mut events = Vec::new();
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
        "escreva",
        &Cancel::default(),
        |e| {
            // A UI would answer from its own thread; answering from another
            // thread here proves the turn really blocks on the channel.
            if let RunEvent::ApprovalNeeded { id, .. } = &e {
                let (tx, id) = (tx.clone(), *id);
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    tx.answer(id, answer);
                });
            }
            events.push(e);
        },
    )
    .unwrap();
    let logged = store.events(&sid, 0, 1000).unwrap();
    let of = |kind: &str| {
        logged
            .iter()
            .filter(|e| e.kind == kind)
            .map(|e| e.payload.clone())
            .collect::<Vec<Value>>()
    };
    assert_eq!(of("turn/start")[0]["mode"], "default");
    // The time on the person is told apart from the tool's own.
    assert!(
        of("tool/result")[0]["approval_ms"].as_u64().unwrap() >= 40,
        "{:?}",
        of("tool/result")
    );
    (
        events,
        dir.path().join("novo.txt").exists(),
        of("approval/wait"),
    )
}

#[test]
fn an_approved_write_runs() {
    let (events, written, waits) = approval_turn(Approval::AllowOnce);
    assert!(events
        .iter()
        .any(|e| matches!(e, RunEvent::ApprovalNeeded { tool, .. } if tool == "write_file")));
    assert!(written);
    // The wait on the person is logged: how long, and what they chose.
    assert_eq!(waits.len(), 1, "{waits:?}");
    assert_eq!(waits[0]["tool"], "write_file");
    assert_eq!(waits[0]["answer"], "once");
    assert_eq!(waits[0]["subagent"], false);
    assert!(waits[0]["waited_ms"].as_u64().unwrap() >= 40, "{waits:?}");
    assert!(waits[0]["asked_ms"].as_i64().unwrap() > 0);
    assert_eq!(waits[0]["call"], "w");
    assert!(
        !waits[0]["reason"].as_str().unwrap().is_empty(),
        "{waits:?}"
    );
}

#[test]
fn a_denied_write_does_not_touch_the_disk_and_tells_the_model() {
    let (events, written, waits) = approval_turn(Approval::Deny);
    assert!(!written);
    assert_eq!(waits.len(), 1, "{waits:?}");
    assert_eq!(waits[0]["answer"], "deny");
    assert!(events.iter().any(|e| matches!(e, RunEvent::ToolResult { ok: false, output_preview, .. } if output_preview.contains("negado"))));
}

#[test]
fn without_an_approval_gate_ask_fails_closed() {
    let dir = workspace();
    let fake = serve(vec![
        calls(&[("s", "shell", json!({"command": "rm -rf alvo"}))]),
        text("ok"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let mut denied = false;
    turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        &policy,
        &sid,
        |e| {
            if let RunEvent::ToolResult { ok: false, .. } = e {
                denied = true;
            }
        },
    )
    .unwrap();
    assert!(denied);
}

#[test]
fn cancel_stops_the_stream_and_keeps_what_was_painted() {
    let fake = serve(vec![sse(&[
        json!({"choices":[{"delta":{"content":"um"}}]}),
        json!({"choices":[{"delta":{"content":"dois"}}]}),
        json!({"choices":[{"delta":{"content":"tres"}}]}),
    ])]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let cancel = Cancel::default();
    let err = run_turn_cancellable(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        None,
        None,
        &sid,
        "m",
        "oi",
        &cancel,
        |e| {
            if matches!(e, RunEvent::Delta(_)) {
                cancel.cancel();
            }
        },
    )
    .unwrap_err();
    assert!(matches!(
        err,
        RunError::Provider(zerith_providers::ProviderError::Cancelled)
    ));
    // The painted text stays, marked as cut; the prompt is not left unanswered.
    let r = rows(&store, &sid);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(r[1].0, Role::Assistant);
    assert!(r[1].1.starts_with("um"), "{r:?}");
    assert!(r[1]
        .1
        .contains("_[resposta interrompida: parada pelo usuário]_"));
    let last = store.messages(&sid, 10, 0).unwrap().pop().unwrap();
    assert_eq!(last.raw.unwrap()["partial"], true);
    // and the next turn replays it as a plain answer, no dangling calls
    let replay = zerith_runtime::compact::replay(&store.recent_messages(&sid, 10).unwrap());
    assert_eq!(replay.len(), 2);
    assert!(replay[1].tool_calls.is_empty());
}

#[test]
fn a_stream_error_after_text_keeps_the_text_with_the_reason() {
    // the connection dies mid-answer: no [DONE], no finish_reason
    let cut = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
               data: {\"choices\":[{\"delta\":{\"content\":\"metade da \"}}]}\n\n"
        .to_string();
    let fake = serve(vec![cut]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let err = run_turn_cancellable(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        None,
        None,
        &sid,
        "m",
        "oi",
        &Cancel::default(),
        |_| {},
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            RunError::Provider(zerith_providers::ProviderError::Transport(_))
        ),
        "{err}"
    );
    let r = rows(&store, &sid);
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(r[1].1.starts_with("metade da "));
    assert!(r[1].1.contains("cortada antes do fim"), "{r:?}");
}

/// Claude stops at max_tokens inside a `write_file`: the call must not run
/// (its JSON is cut), the model is told why in a tool result, and the turn
/// goes on instead of looping on invalid JSON.
#[test]
fn a_tool_call_cut_by_the_output_cap_is_not_run() {
    let dir = workspace();
    let fake = serve(vec![
        anthropic_sse(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":7}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu1","name":"write_file","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"big.txt\",\"content\":\"aaaa"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":32000}}),
            json!({"type":"message_stop"}),
        ]),
        anthropic_sse(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":20}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"vou dividir"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ]),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let mut events = Vec::new();
    let report = turn(
        &store,
        &client(&fake.url, Protocol::Anthropic),
        &policy,
        &sid,
        |e| events.push(e),
    )
    .unwrap();
    assert_eq!(report.text, "vou dividir");
    assert!(
        !dir.path().join("big.txt").exists(),
        "half a file was written"
    );
    assert!(events.iter().any(|e| matches!(
        e,
        RunEvent::ToolResult { ok: false, output_preview, .. }
            if output_preview.contains("cortada pelo limite de saída")
    )));
    let seen = fake.seen.lock().unwrap();
    assert_eq!(
        seen[0].1["max_tokens"], 8192,
        "non-Claude model name: safe default"
    );
    let msgs = seen[1].1["messages"].as_array().unwrap();
    let last = msgs.last().unwrap();
    assert_eq!(last["content"][0]["tool_use_id"], "tu1");
    assert!(last["content"][0]["content"]
        .as_str()
        .unwrap()
        .contains("escreva o arquivo em partes"));
}

/// A text answer cut by the output cap used to end the turn with the work
/// half done (a 32k-token plan in one step). The turn now asks the model to
/// continue in parts, and the final answer is the continuation.
#[test]
fn a_text_answer_cut_by_the_output_cap_resumes_instead_of_ending() {
    let dir = workspace();
    let fake = serve(vec![
        anthropic_sse(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":7}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"plano muito long"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":32000}}),
            json!({"type":"message_stop"}),
        ]),
        anthropic_sse(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":20}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"terminei em partes"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ]),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let report = turn(
        &store,
        &client(&fake.url, Protocol::Anthropic),
        &policy,
        &sid,
        |_| {},
    )
    .unwrap();
    assert_eq!(report.text, "terminei em partes");
    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "the cut answer must be resumed");
    let msgs = seen[1].1["messages"].as_array().unwrap();
    let last = msgs.last().unwrap().to_string();
    assert!(last.contains("continue de onde parou"), "{last}");
}

#[test]
fn a_429_is_retried_before_anything_streams() {
    let fake = serve(vec![
        status(429, "Retry-After: 0\r\n", "slow down"),
        status(503, "", "busy"),
        text("depois"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let report = run_turn_cancellable(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        None,
        None,
        &sid,
        "m",
        "oi",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.text, "depois");
    assert_eq!(fake.seen.lock().unwrap().len(), 3);
}

#[test]
fn a_429_that_never_clears_is_a_rate_limit_error() {
    let r = || status(429, "Retry-After: 0\r\n", "no");
    let fake = serve(vec![r(), r(), r()]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let err = run_turn_cancellable(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        None,
        None,
        &sid,
        "m",
        "oi",
        &Cancel::default(),
        |_| {},
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            RunError::Provider(zerith_providers::ProviderError::RateLimited { .. })
        ),
        "{err}"
    );
}

#[test]
fn a_malformed_answer_is_an_error_not_an_empty_reply() {
    let garbage = || status(200, "Content-Type: text/plain\r\n", "<html>proxy</html>");
    let fake = serve(vec![garbage(), garbage()]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let err = run_turn_cancellable(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        None,
        None,
        &sid,
        "m",
        "oi",
        &Cancel::default(),
        |_| {},
    );
    assert!(err.is_err());
    assert_eq!(rows(&store, &sid).len(), 1, "no assistant row was invented");
}

#[test]
fn a_long_session_replays_its_newest_messages_including_the_prompt() {
    let fake = serve(vec![text("ok")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    // 100 user messages: past the largest profile window (80).
    for i in 0..200 {
        let role = if i % 2 == 0 {
            Role::User
        } else {
            Role::Assistant
        };
        store
            .append(&sid, &NewMessage::new(role, format!("msg {i}")))
            .unwrap();
    }
    run_turn_cancellable(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        None,
        None,
        &sid,
        "m",
        "PERGUNTA ATUAL",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let seen = fake.seen.lock().unwrap();
    let msgs = seen[0].1["messages"].as_array().unwrap();
    assert_eq!(msgs.last().unwrap()["content"], "PERGUNTA ATUAL");
    assert!(msgs.iter().all(|m| m["content"] != "msg 0"));
    assert!(msgs.iter().any(|m| m["content"] == "msg 199"));
}

#[test]
fn the_history_option_bounds_what_the_model_sees() {
    let fake = serve(vec![text("ok")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    for i in 0..30 {
        store
            .append(&sid, &NewMessage::new(Role::User, format!("msg {i}")))
            .unwrap();
    }
    run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext::default(),
        AgentOptions {
            history: 5,
            ..Default::default()
        },
        &sid,
        "m",
        "AGORA",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let seen = fake.seen.lock().unwrap();
    let msgs = seen[0].1["messages"].as_array().unwrap();
    // System prompt plus the five newest rows, the prompt among them.
    assert_eq!(msgs.len(), 6);
    assert_eq!(msgs.last().unwrap()["content"], "AGORA");
    assert!(msgs.iter().all(|m| m["content"] != "msg 24"));
}

#[test]
fn the_step_limit_stops_a_model_that_never_stops_calling_tools() {
    let dir = workspace();
    std::fs::write(dir.path().join("a.txt"), "A").unwrap();
    let c = || calls(&[("c", "read_file", json!({"path": "a.txt"}))]);
    let fake = serve(vec![c(), c()]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let reg = Registry::new();
    let report = run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext::default(),
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&policy),
            max_steps: 2,
            ..Default::default()
        },
        &sid,
        "m",
        "loop",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(
        report.text.contains("limite de 2 passos"),
        "{}",
        report.text
    );
    assert_eq!(report.stop_reason, "max_steps");
    // Only reads, so no extension: the last request asks for text, not tools.
    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen[0].1["tool_choice"], "auto");
    assert_eq!(seen[1].1["tool_choice"], "none");
}

/// Warnings are not enough: a model that keeps alternating the same two
/// reads, lap after lap, ends the turn with a clear stopping point instead
/// of spending the whole budget.
#[test]
fn a_model_that_ignores_loop_warnings_is_stopped() {
    let dir = workspace();
    std::fs::write(dir.path().join("a.txt"), "A").unwrap();
    std::fs::write(dir.path().join("b.txt"), "B").unwrap();
    let responses: Vec<String> = (0..12)
        .map(|i| {
            let name = if i % 2 == 0 { "a.txt" } else { "b.txt" };
            calls(&[("c", "read_file", json!({"path": name}))])
        })
        .collect();
    let fake = serve(responses);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let reg = Registry::new();
    let report = run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext::default(),
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&policy),
            max_steps: 20,
            ..Default::default()
        },
        &sid,
        "m",
        "leia",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.stop_reason, "stuck", "{}", report.text);
    assert!(report.text.contains("Interrompi"), "{}", report.text);
}

/// A turn that keeps changing files at its step budget is still producing
/// work: it gets a measured extension instead of being cut mid-task. A turn
/// that only reads does not (the test above).
#[test]
fn a_turn_that_keeps_working_gets_extra_steps_past_its_budget() {
    let dir = workspace();
    let write = |id: &str, path: &str| {
        calls(&[(id, "write_file", json!({"path": path, "content": "novo"}))])
    };
    let fake = serve(vec![
        write("w1", "a.txt"),
        write("w2", "b.txt"),
        text("pronto"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::AcceptEdits,
        dir.path(),
    );
    let reg = Registry::new();
    let mut notes = Vec::new();
    let report = run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext::default(),
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&policy),
            max_steps: 2,
            ..Default::default()
        },
        &sid,
        "m",
        "faça",
        &Cancel::default(),
        |e| {
            if let RunEvent::Notice { text } = e {
                notes.push(text);
            }
        },
    )
    .unwrap();
    assert_eq!(report.stop_reason, "done", "{}", report.text);
    assert_eq!(report.text, "pronto");
    assert!(
        notes.iter().any(|n| n.contains("orçamento estendido")),
        "{notes:?}"
    );
    assert_eq!(fake.seen.lock().unwrap().len(), 3, "the turn went on");
    // It was writing, so its last budgeted step kept the tools.
    assert_eq!(fake.seen.lock().unwrap()[1].1["tool_choice"], "auto");
}

/// On the next-to-last step the turn asks for a wrap-up; a model that obeys
/// answers with a tidy summary and no tool call. The last request may complete
/// the task normally, so the report says it finished instead of reporting the
/// step limit. A tool call made on that last request is still a cut turn.
#[test]
fn a_wrap_up_on_the_last_step_can_finish_the_task() {
    let dir = workspace();
    std::fs::write(dir.path().join("a.txt"), "A").unwrap();
    let c = || calls(&[("c", "read_file", json!({"path": "a.txt"}))]);
    let fake = serve(vec![c(), text("Fiz metade. Para continuar: …")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let reg = Registry::new();
    let report = run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext::default(),
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&policy),
            max_steps: 2,
            ..Default::default()
        },
        &sid,
        "m",
        "tarefa longa",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.stop_reason, "done", "{}", report.text);
    assert!(report.text.contains("Fiz metade"));
}

#[test]
fn a_turn_that_ends_by_itself_reports_done() {
    let fake = serve(vec![text("olá")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let report = run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext::default(),
        AgentOptions::default(),
        &sid,
        "m",
        "oi",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.stop_reason, "done");
}

fn anthropic_sse(events: &[Value]) -> String {
    let mut s = String::from(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    for e in events {
        s.push_str(&format!(
            "event: {}\ndata: {e}\n\n",
            e["type"].as_str().unwrap()
        ));
    }
    s
}

#[test]
fn anthropic_streams_tool_use_and_gets_tool_results_back() {
    let dir = workspace();
    std::fs::write(dir.path().join("a.txt"), "dados").unwrap();
    let fake = serve(vec![
        anthropic_sse(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":7}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"vou ler"}}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu1","name":"read_file","input":{}}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"a.txt\"}"}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}),
            json!({"type":"message_stop"}),
        ]),
        anthropic_sse(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":20}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"diz dados"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ]),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let mut events = Vec::new();
    let report = turn(
        &store,
        &client(&fake.url, Protocol::Anthropic),
        &policy,
        &sid,
        |e| events.push(e),
    )
    .unwrap();
    assert_eq!(report.text, "diz dados");
    assert_eq!(report.prompt_tokens, 27);
    assert_eq!(
        report.last_prompt_tokens, 20,
        "the last step alone: the window fill"
    );
    assert!(events.contains(&RunEvent::Reasoning("vou ler".into())));
    assert!(events.contains(&RunEvent::ToolCall {
        id: "tu1".into(),
        name: "read_file".into(),
        args: r#"{"path":"a.txt"}"#.into(),
    }));

    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen[0].0, "/v1/messages");
    assert!(seen[0].1["system"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Zerith"));
    assert_eq!(
        seen[0].1["system"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert!(seen[0].1["tools"][0]["input_schema"].is_object());
    let msgs = seen[1].1["messages"].as_array().unwrap();
    let last = msgs.last().unwrap();
    assert_eq!(last["role"], "user");
    assert_eq!(last["content"][0]["type"], "tool_result");
    assert_eq!(last["content"][0]["tool_use_id"], "tu1");
    assert!(last["content"][0]["content"]
        .as_str()
        .unwrap()
        .contains("dados"));
}

#[cfg(not(windows))]
const HOOK_EXIT2: &str = "echo proibido pelo hook 1>&2; exit 2";
#[cfg(windows)]
const HOOK_EXIT2: &str = "echo proibido pelo hook 1>&2 & exit /b 2";

#[cfg(not(windows))]
const HOOK_DENY: &str = r#"echo '{"decision":"deny","reason":"recusado json"}'"#;
#[cfg(windows)]
const HOOK_DENY: &str = r#"echo {"decision":"deny","reason":"recusado json"}"#;

#[cfg(not(windows))]
const HOOK_CONTEXT: &str = r#"echo '{"additional_context":"lembrete do hook"}'"#;
#[cfg(windows)]
const HOOK_CONTEXT: &str = r#"echo {"additional_context":"lembrete do hook"}"#;

#[cfg(not(windows))]
fn stop_once_cmd(marker: &std::path::Path, reason: &str) -> String {
    let p = marker.display().to_string().replace('\'', "'\\''");
    format!(
        "if [ ! -f '{p}' ]; then : > '{p}' && printf '%s\\n' '{{\"continue\":false,\"reason\":\"{reason}\"}}'; fi"
    )
}

#[cfg(windows)]
fn stop_once_cmd(marker: &std::path::Path, reason: &str) -> String {
    format!(
        "if not exist \"{p}\" (break > \"{p}\" & echo {{\"continue\":false,\"reason\":\"{reason}\"}})",
        p = marker.display()
    )
}

#[test]
fn user_prompt_submit_hook_blocks_without_persisting_prompt() {
    for (cmd, expected) in [(HOOK_EXIT2, "proibido"), (HOOK_DENY, "recusado json")] {
        let fake = serve(vec![]);
        let store = Store::open_in_memory().unwrap();
        let sid = session(&store);
        let mut settings = zerith_core::Settings::default();
        settings
            .hooks
            .user_prompt_submit
            .push(zerith_core::settings::HookSpec {
                matcher: None,
                command: cmd.into(),
                timeout_ms: 5_000,
            });
        let err = run_agent_turn(
            &store,
            &client(&fake.url, Protocol::OpenAi),
            TurnContext {
                settings: Some(&settings),
                ..TurnContext::default()
            },
            AgentOptions::default(),
            &sid,
            "m",
            "oi",
            &Cancel::default(),
            |_| {},
        )
        .unwrap_err();
        assert!(
            matches!(err, RunError::Blocked(ref r) if r.contains(expected)),
            "unexpected error: {err:?}"
        );
        assert!(rows(&store, &sid).is_empty(), "prompt should not persist");
        assert!(fake.seen.lock().unwrap().is_empty());
    }
}

#[test]
fn user_prompt_submit_hook_injects_additional_context() {
    let fake = serve(vec![text("ok")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let mut settings = zerith_core::Settings::default();
    settings
        .hooks
        .user_prompt_submit
        .push(zerith_core::settings::HookSpec {
            matcher: None,
            command: HOOK_CONTEXT.into(),
            timeout_ms: 5_000,
        });
    let report = run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext {
            settings: Some(&settings),
            ..TurnContext::default()
        },
        AgentOptions::default(),
        &sid,
        "m",
        "oi",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.text, "ok");

    let seen = fake.seen.lock().unwrap();
    let msgs = seen[0].1["messages"].as_array().unwrap();
    let contents: Vec<&str> = msgs.iter().filter_map(|m| m["content"].as_str()).collect();
    assert!(contents.contains(&"oi"), "{contents:?}");
    assert!(contents.contains(&"lembrete do hook"), "{contents:?}");

    let stored = store.messages(&sid, 100, 0).unwrap();
    assert!(stored.iter().any(|m| {
        m.role == Role::User
            && m.content == "lembrete do hook"
            && m.raw == Some(json!({"hook_context": true}))
    }));
}

#[test]
fn stop_hook_continue_false_runs_another_step_with_reason() {
    let dir = workspace();
    let marker = dir.path().join("stop.once");
    let fake = serve(vec![text("rascunho"), text("finalizado")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let mut settings = zerith_core::Settings::default();
    settings.hooks.stop.push(zerith_core::settings::HookSpec {
        matcher: None,
        command: stop_once_cmd(&marker, "rode os testes"),
        timeout_ms: 5_000,
    });
    let mut events = Vec::new();
    let report = run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext {
            settings: Some(&settings),
            ..TurnContext::default()
        },
        AgentOptions::default(),
        &sid,
        "m",
        "oi",
        &Cancel::default(),
        |e| events.push(e),
    )
    .unwrap();
    assert_eq!(report.text, "finalizado");
    assert!(events.contains(&RunEvent::Step { n: 2 }));

    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let second_msgs = seen[1].1["messages"].as_array().unwrap();
    let last = second_msgs.last().unwrap();
    assert_eq!(last["role"], "user");
    assert_eq!(last["content"], "rode os testes");

    let stored = store.messages(&sid, 100, 0).unwrap();
    assert!(stored.iter().any(|m| {
        m.role == Role::User
            && m.content == "rode os testes"
            && m.raw == Some(json!({"hook_stop": true}))
    }));
}

/// A host built from the execution profile gets the profile's step limit.
#[test]
fn the_profile_sets_the_step_limit() {
    use zerith_core::settings::Profile;
    for p in [Profile::Economy, Profile::Balanced, Profile::Performance] {
        assert_eq!(AgentOptions::for_profile(p).max_steps, p.limits().max_steps);
    }
}

/// The budget line rides as synthetic context (`tool_context`), never as a
/// message from the person, and the model sees it on the next request.
#[test]
fn the_step_budget_is_told_to_the_model_as_synthetic_context() {
    let dir = workspace();
    for f in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.path().join(f), f).unwrap();
    }
    // The line comes at 75% of the steps: step 3 of 4.
    let fake = serve(vec![
        calls(&[("c1", "read_file", json!({"path": "a.txt"}))]),
        calls(&[("c2", "read_file", json!({"path": "b.txt"}))]),
        calls(&[("c3", "read_file", json!({"path": "c.txt"}))]),
        text("pronto"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let reg = Registry::new();
    run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext::default(),
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&policy),
            max_steps: 4,
            ..Default::default()
        },
        &sid,
        "m",
        "faça",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    let row = store
        .messages(&sid, 100, 0)
        .unwrap()
        .into_iter()
        .find(|m| m.content.contains("[orçamento: passo 3 de 4"))
        .expect("budget line stored");
    assert_eq!(row.role, Role::User);
    let raw = row.raw.unwrap();
    assert_eq!(raw["tool_context"], true);
    // A one-turn note: replayed while the cache is warm, dropped when cold.
    assert_eq!(raw["nudge"], true);
    let fourth = fake.seen.lock().unwrap()[3].1.to_string();
    assert!(fourth.contains("[orçamento: passo 3 de 4"), "{fourth}");
}

#[test]
fn dynamic_reminder_persists_and_pinned_note_is_not_duplicated_across_turns() {
    let dir = workspace();
    let fake1 = serve(vec![text("resposta 1")]);
    let fake2 = serve(vec![text("resposta 2")]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);

    let mut settings = zerith_core::Settings::default();
    settings.context.pinned_instructions = Some("sempre rode testes".into());
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );

    let r1 = run_agent_turn(
        &store,
        &client(&fake1.url, Protocol::OpenAi),
        TurnContext {
            settings: Some(&settings),
            project_dir: Some(dir.path()),
            no_project_instructions: true,
            ..TurnContext::default()
        },
        AgentOptions {
            policy: Some(&policy),
            dynamic_context: Some("lembrete dinamico 1".into()),
            ..Default::default()
        },
        &sid,
        "m",
        "oi",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(r1.user_message_id.is_some());

    let r2 = run_agent_turn(
        &store,
        &client(&fake2.url, Protocol::OpenAi),
        TurnContext {
            settings: Some(&settings),
            project_dir: Some(dir.path()),
            no_project_instructions: true,
            ..TurnContext::default()
        },
        AgentOptions {
            policy: Some(&policy),
            dynamic_context: Some("lembrete dinamico 2".into()),
            ..Default::default()
        },
        &sid,
        "m",
        "tudo bem?",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert!(r2.user_message_id.is_some());

    let seen1 = fake1.seen.lock().unwrap();
    let seen2 = fake2.seen.lock().unwrap();
    let msgs1 = seen1[0].1["messages"].as_array().unwrap();
    let msgs2 = seen2[0].1["messages"].as_array().unwrap();

    // Every message sent on Turn 1 must appear byte-identically as the prefix of Turn 2.
    assert!(msgs2.len() > msgs1.len());
    assert_eq!(&msgs2[..msgs1.len()], &msgs1[..]);

    // Pinned note must appear only once in Turn 2's messages and once in the store.
    let pinned_count = msgs2
        .iter()
        .filter(|m| {
            m["content"]
                .as_str()
                .is_some_and(|c| c.contains("sempre rode testes"))
        })
        .count();
    assert_eq!(pinned_count, 1, "pinned_note duplicated: {msgs2:?}");

    let stored = store.messages(&sid, 100, 0).unwrap();
    let dyn_rows: Vec<_> = stored
        .iter()
        .filter(|m| m.raw == Some(json!({"dynamic_reminder": true})))
        .collect();
    assert_eq!(dyn_rows.len(), 2);
}

/// Claude's safety classifier declined before writing anything: the step
/// goes once to Claude Opus 5.5 on the same account instead of ending empty.
#[test]
fn a_classifier_refusal_is_answered_by_claude_opus() {
    use zerith_core::settings::{AccountEntry, WireProtocol};
    let claude = serve(vec![
        anthropic_sse(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":7}}}),
            json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber"}},"usage":{"output_tokens":0}}),
            json!({"type":"message_stop"}),
        ]),
        anthropic_sse(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":7}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"porta Eth1/3 down"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}),
            json!({"type":"message_stop"}),
        ]),
    ]);
    let settings = zerith_core::Settings {
        accounts: vec![AccountEntry {
            id: "claude".into(),
            provider: "ollama".into(),
            base_url: Some(claude.url.clone()),
            protocol: Some(WireProtocol::Anthropic),
            enabled: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let mut notices = Vec::new();
    let report = run_agent_turn(
        &store,
        &client(&claude.url, Protocol::Anthropic),
        TurnContext {
            settings: Some(&settings),
            ..TurnContext::default()
        },
        AgentOptions::default(),
        &sid,
        "claude:claude-sonnet-5-5",
        "olhe a porta do switch",
        &Cancel::default(),
        |e| {
            if let RunEvent::Notice { text } = e {
                notices.push(text);
            }
        },
    )
    .unwrap();
    assert_eq!(report.text, "porta Eth1/3 down");
    assert_ne!(report.stop_reason, "refused");
    assert!(
        notices
            .iter()
            .any(|n| n.contains("refusal:cyber") && n.contains("claude-opus-5-5")),
        "{notices:?}"
    );
    let seen = claude.seen.lock().unwrap();
    // Anthropic's own fallback is asked for first, on the same request.
    assert_eq!(seen[0].1["fallbacks"], "default");
    assert_eq!(seen[1].1["model"], "claude-opus-5-5");
}

/// The provider said the prompt does not fit (a failover to a smaller
/// window): the request is shrunk without a model call and sent again,
/// instead of ending the turn, and the same body is not retried blocking.
#[test]
fn a_context_overflow_shrinks_the_request_and_tries_again() {
    let big = "linha de log antiga ".repeat(400);
    let fake = serve(vec![
        status(
            400,
            "Content-Type: application/json\r\n",
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
        ),
        text("resumi e segui"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    for i in 0..6 {
        store
            .append(
                &sid,
                &NewMessage::new(Role::User, format!("pedido antigo {i}: {big}")),
            )
            .unwrap();
        store
            .append(
                &sid,
                &NewMessage::new(Role::Assistant, format!("resposta {i}: {big}")),
            )
            .unwrap();
    }
    let report = run_agent_turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        TurnContext::default(),
        AgentOptions::default(),
        &sid,
        "m",
        "continue",
        &Cancel::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.text, "resumi e segui");
    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "no blocking retry of the same body");
    let size = |i: usize| seen[i].1["messages"].to_string().len();
    assert!(
        size(1) < size(0),
        "second request is smaller: {} vs {}",
        size(1),
        size(0)
    );
    // The person's latest message is never cut.
    assert!(seen[1].1["messages"].to_string().contains("continue"));
}

#[test]
fn a_shell_sleep_ends_when_the_background_job_does() {
    if zerith_core::shellparse::Dialect::NATIVE() != zerith_core::shellparse::Dialect::Sh {
        return;
    }
    let fake = serve(vec![
        calls(&[(
            "j",
            "shell",
            json!({"command": "sleep 1; echo pronto", "run_in_background": true}),
        )]),
        calls(&[("w", "shell", json!({"command": "sleep 60; echo depois"}))]),
        text("feito"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let ws = workspace();
    let policy = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, ws.path());
    let started = std::time::Instant::now();
    turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        &policy,
        &sid,
        |_| {},
    )
    .unwrap();
    println!(
        "MEDIDA espera de job: tempo={:.1}s",
        started.elapsed().as_secs_f32()
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(30),
        "woke on the job"
    );
    let waited = rows(&store, &sid)
        .into_iter()
        .find(|(_, c)| c.contains("depois") && c.contains("[zerith: esperou"))
        .expect("the wait is reported with the rest of the command");
    assert!(waited.1.contains("um job terminou"), "{}", waited.1);
}

/// 22/12: a turn following a 20 min deploy with `sleep` + `process output` was
/// cut as a loop with the deploy still running. The third wait lasts as long
/// as the job does.
#[test]
fn following_a_long_job_is_not_a_loop() {
    if zerith_core::shellparse::Dialect::NATIVE() != zerith_core::shellparse::Dialect::Sh {
        return;
    }
    // Two waits that end with the job still running (its new lines come in
    // `process output`), then one asked for a minute that must outlast them.
    let fake = serve(vec![
        calls(&[(
            "j",
            "shell",
            json!({"command": "for i in 1 2 3 4 5 6 7; do echo etapa $i; sleep 1; done; echo publicado", "run_in_background": true}),
        )]),
        calls(&[("w1", "sleep", json!({"seconds": 1}))]),
        calls(&[("w2", "sleep", json!({"seconds": 1}))]),
        calls(&[("w3", "sleep", json!({"seconds": 60}))]),
        text("deploy conferido"),
    ]);
    let store = Store::open_in_memory().unwrap();
    let sid = session(&store);
    let ws = workspace();
    let policy = Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, ws.path());
    let started = std::time::Instant::now();
    let report = turn(
        &store,
        &client(&fake.url, Protocol::OpenAi),
        &policy,
        &sid,
        |_| {},
    )
    .unwrap();
    println!(
        "MEDIDA espera de deploy: passos={} tempo={:.1}s fim={}",
        fake.seen.lock().unwrap().len(),
        started.elapsed().as_secs_f32(),
        report.stop_reason
    );
    assert_eq!(report.text, "deploy conferido");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    assert!(rows(&store, &sid)
        .iter()
        .any(|(_, c)| c.contains("pelo job") && c.contains("um job terminou")));
}

#[test]
fn the_learning_review_leaves_room_for_a_reasoning_model_to_answer() {
    use zerith_runtime::learn::{ClientReviewer, Reviewer};
    let reply =
        json!({"choices":[{"message":{"content":"{}"},"finish_reason":"stop"}]}).to_string();
    let fake = serve(vec![format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )]);
    let c = client(&fake.url, Protocol::OpenAi);
    let reviewer = ClientReviewer {
        client: &c,
        model: "deepseek-v4.1-flash",
        record: None,
    };
    assert_eq!(reviewer.review("s", "d", &Cancel::default()).unwrap(), "{}");
    let body = fake.seen.lock().unwrap()[0].1.clone();
    assert_eq!(body["max_tokens"], 16_000, "{body}");
    assert_eq!(body["reasoning_effort"], "low", "{body}");
}
/// The checklist through whole turns: the model that forgets it is reminded,
/// the last step closes with the answer, and the next request starts clean.
#[test]
fn the_checklist_follows_the_turn_and_a_finished_one_leaves() {
    let dir = workspace();
    std::fs::write(dir.path().join("a.txt"), "x").unwrap();
    let store = Store::open(dir.path().join("t.db")).unwrap();
    let sid = session(&store);
    let policy = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );

    let plan = |a: &str, b: &str| json!({"steps": [{"title": "ler", "status": a}, {"title": "resumir", "status": b}]});
    let mut replies = vec![calls(&[(
        "p1",
        "task_plan",
        plan("in_progress", "pending"),
    )])];
    for i in 0..8 {
        let args = json!({"path": "a.txt", "offset": i + 1});
        replies.push(calls(&[(&format!("r{i}"), "read_file", args)]));
    }
    replies.push(calls(&[(
        "p2",
        "task_plan",
        plan("completed", "in_progress"),
    )]));
    replies.push(text("pronto"));
    replies.push(text("outro assunto"));
    let fake = serve(replies);
    let client = client(&fake.url, Protocol::OpenAi);

    let mut lists = Vec::new();
    turn(&store, &client, &policy, &sid, |e| {
        if let RunEvent::Tasks { items } = e {
            lists.push(items);
        }
    })
    .unwrap();
    let last: Vec<_> = lists.last().unwrap().iter().map(|t| t.status).collect();
    assert_eq!(last, [zerith_sessions::TodoStatus::Completed; 2]);
    let sent = |i: usize| fake.seen.lock().unwrap()[i].1.to_string();
    assert!(!sent(8).contains("lista de etapas"), "too early");
    assert!(sent(9).contains("lista de etapas"), "{}", sent(9));

    let mut cleared = false;
    turn(&store, &client, &policy, &sid, |e| {
        cleared |= matches!(e, RunEvent::Tasks { items } if items.is_empty());
    })
    .unwrap();
    assert!(cleared);
    assert!(store.todo_list(&sid).unwrap().is_empty());
}
