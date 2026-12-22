//! Integration tests of the local HTTP/SSE API with a scripted turn executor:
//! no model, no gateway, no network beyond loopback.

mod common;

use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use zerith_mobile::engine::ExecOutcome;
use zerith_sessions::{NewMessage, Role, SessionSource, Store};

fn msg(role: Role, content: &str) -> NewMessage {
    NewMessage::new(role, content)
}

// ---------------------------------------------------------------------------
// Health, bootstrap, CORS
// ---------------------------------------------------------------------------

#[test]
fn health_bootstrap_and_cors() {
    let env = TestEnv::start(mock(|job, _io, _emit| {
        ExecOutcome::Done(report(job, "ok", 1, None))
    }));

    // GET /v1/health
    let (s, h) = env.get("/v1/health");
    assert_eq!(s, 200);
    assert_eq!(h["ok"], true);
    assert_eq!(h["name"], "Zerith");
    assert_eq!(h["version"], zerith_core::VERSION);
    assert_eq!(h["protocol"], 1);
    assert!(h["time"].as_i64().unwrap() > 0);
    assert!(!h["hostname"].as_str().unwrap().is_empty());
    assert_eq!(h["os"], zerith_mobile::config::os_name());
    assert_eq!(h["workspace"], env.workspace.to_string_lossy().as_ref());

    // GET /v1/bootstrap (no providers/models configured in the temp root)
    let (s, b) = env.get("/v1/bootstrap");
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["server"]["name"], "Zerith");
    assert_eq!(b["server"]["version"], zerith_core::VERSION);
    assert!(!b["server"]["hostname"].as_str().unwrap().is_empty());
    assert_eq!(b["server"]["os"], zerith_mobile::config::os_name());
    assert_eq!(b["server"]["arch"], std::env::consts::ARCH);
    assert_eq!(b["agent"]["name"], "PC-Testes");
    assert_eq!(
        b["agent"]["workspace"],
        env.workspace.to_string_lossy().as_ref()
    );
    assert_eq!(
        b["defaultWorkspace"],
        env.workspace.to_string_lossy().as_ref()
    );
    assert_eq!(
        b["workspaces"][0]["path"],
        env.workspace.to_string_lossy().as_ref()
    );
    assert_eq!(b["workspaces"][0]["name"], "projeto");
    assert_eq!(
        b["capabilities"],
        json!({"tools": true, "approvals": true, "questions": true, "steer": true, "attachments": false})
    );
    assert_eq!(b["models"], json!([]));
    assert!(b["defaultModel"].is_null());
    // Nothing that looks like a secret or a keyring path leaks.
    let text = b.to_string();
    for forbidden in ["token", "api_key", "apiKey", "secret", "keyring"] {
        assert!(
            !text.to_ascii_lowercase().contains(forbidden),
            "bootstrap vazou {forbidden}: {text}"
        );
    }

    // The local API has no authentication (loopback only), so it must never
    // act as a CORS endpoint: a browser page must not be able to read it.
    // 1) A bare OPTIONS (no Origin) still answers 204, without any ACAO header.
    let raw = env.raw("OPTIONS * HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 204 No Content\r\n"), "{raw}");
    assert!(
        !raw.to_ascii_lowercase().contains("access-control-"),
        "{raw}"
    );
    let (s, _) = env.request("OPTIONS", "/v1/sessions", None);
    assert_eq!(s, 204);

    // 2) A browser preflight (Origin + Access-Control-Request-*) is refused.
    let raw = env.raw("OPTIONS * HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: authorization, content-type\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{raw}");
    assert!(raw.contains("\"code\":\"forbidden\""), "{raw}");
    assert!(
        !raw.to_ascii_lowercase().contains("access-control-"),
        "{raw}"
    );

    // 3) A simple cross-origin request (Origin, no preflight) is refused too.
    let raw = env.raw(
        "GET /v1/sessions HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\n\r\n",
    );
    assert!(raw.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{raw}");
    assert!(raw.contains("\"code\":\"forbidden\""), "{raw}");

    // 4) Cross-site fetch metadata (browser fetch from another site) is refused.
    let raw = env
        .raw("GET /v1/sessions HTTP/1.1\r\nHost: 127.0.0.1\r\nSec-Fetch-Site: cross-site\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{raw}");

    // 5) Non-loopback Host is a DNS-rebinding attempt: refused.
    let raw = env.raw("GET /v1/sessions HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{raw}");
    let raw = env.raw("GET /v1/sessions HTTP/1.1\r\nHost: 127.0.0.1.evil.example:8787\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{raw}");
    // Loopback spellings accepted: localhost:port and [::1]:port.
    let raw = env.raw("OPTIONS /v1/sessions HTTP/1.1\r\nHost: localhost:8787\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 204 No Content\r\n"), "{raw}");
    let raw = env.raw("OPTIONS /v1/sessions HTTP/1.1\r\nHost: [::1]:8787\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 204 No Content\r\n"), "{raw}");

    // Unknown route / wrong method.
    let (s, e) = env.get("/v1/nao-existe");
    assert_error(s, &e, 404, "not_found");
    let (s, e) = env.request("DELETE", "/v1/health", None);
    assert_error(s, &e, 405, "method_not_allowed");
    let (s, e) = env.get("/v1/sessions/abc/desconhecido");
    assert_error(s, &e, 404, "not_found");
    // Error responses carry no CORS header either.
    let raw = env.raw("GET /v1/nada HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 404 Not Found\r\n"), "{raw}");
    assert!(
        !raw.to_ascii_lowercase().contains("access-control-"),
        "{raw}"
    );

    // Pairing without a configured connector: 503 gateway_unavailable.
    let (s, e) = env.post("/v1/pairing", json!({}));
    assert_error(s, &e, 503, "gateway_unavailable");

    // Connector diagnostics for a non-configured backend.
    let (s, c) = env.get("/v1/connector");
    assert_eq!(s, 200);
    assert_eq!(c["configured"], false);
    assert_eq!(c["online"], false);
    assert!(c["gateway"].is_null());
    assert_eq!(c["agentName"], "PC-Testes");
}

// ---------------------------------------------------------------------------
// Sessions CRUD, listing, previews, search, pagination
// ---------------------------------------------------------------------------

#[test]
fn sessions_crud_listing_search_and_pagination() {
    let env = TestEnv::start(mock(|job, _io, _emit| {
        ExecOutcome::Done(report(job, "ok", 1, None))
    }));
    let ws2 = env.dir.path().join("outro-projeto");
    std::fs::create_dir_all(&ws2).unwrap();
    let ws2_text = ws2.to_string_lossy().into_owned();
    let default_ws = env.workspace.to_string_lossy().into_owned();

    // Create with title, workspace and model.
    let a = env.create_session(
        json!({"title": "  Minha conversa  ", "workspace": ws2_text, "model": "mock:modelo-x"}),
    );
    std::thread::sleep(Duration::from_millis(5));
    let a_id = a["id"].as_str().unwrap().to_string();
    assert_eq!(a["title"], "Minha conversa");
    assert_eq!(a["source"], "native");
    assert_eq!(a["archived"], false);
    assert_eq!(a["model"], "mock:modelo-x");
    assert!(a["provider"].is_string());
    assert_eq!(a["workspace"], ws2_text);
    assert_eq!(a["preview"], "");
    assert_eq!(a["messageCount"], 0);
    assert_eq!(a["running"], false);
    assert!(a["createdAt"].as_i64().unwrap() > 0);
    assert!(a["updatedAt"].as_i64().unwrap() >= a["createdAt"].as_i64().unwrap());

    // Defaults: placeholder title, default workspace, no model.
    let b = env.create_session(json!({"title": "   "}));
    std::thread::sleep(Duration::from_millis(5));
    let b_id = b["id"].as_str().unwrap().to_string();
    assert_eq!(b["title"], "Nova conversa");
    assert_eq!(b["workspace"], default_ws);
    assert!(b["model"].is_null());
    assert!(b["provider"].is_string());
    assert_eq!(b["running"], false);
    assert_eq!(
        b["createdAt"], b["updatedAt"],
        "sem alterações posteriores, updatedAt = createdAt"
    );

    // Long titles are trimmed to 120 chars.
    let long_title = format!("  {}  ", "T".repeat(140));
    let c = env.create_session(json!({"title": long_title}));
    std::thread::sleep(Duration::from_millis(5));
    let c_id = c["id"].as_str().unwrap().to_string();
    assert_eq!(c["title"].as_str().unwrap().chars().count(), 120);

    // Validation of create.
    let (s, e) = env.post(
        "/v1/sessions",
        json!({"workspace": env.dir.path().join("nao-existe").to_string_lossy()}),
    );
    assert_error(s, &e, 400, "bad_request");
    assert!(e["error"].as_str().unwrap().contains("workspace"), "{e}");
    let (s, e) = env.post_text("/v1/sessions", "{isto não é json");
    assert_error(s, &e, 400, "bad_request");
    let (s, e) = env.post("/v1/sessions", json!(["não", "é", "objeto"]));
    assert_error(s, &e, 400, "bad_request");
    let (s, e) = env.post("/v1/sessions", json!({"title": 42}));
    assert_error(s, &e, 400, "bad_request");
    // Empty body creates a default session.
    let (s, d) = env.post_text("/v1/sessions", "");
    assert_eq!(s, 201, "{d}");
    assert_eq!(d["session"]["title"], "Nova conversa");
    let d_id = d["session"]["id"].as_str().unwrap().to_string();

    // Persist a conversation in A (user, assistant with reasoning/tokens, tool, system).
    {
        let st = Store::open(env.root.join("zerith.db")).unwrap();
        st.append(&a_id, &msg(Role::User, "Qual a previsão do tempo?"))
            .unwrap();
        let mut assistant = msg(Role::Assistant, "Vai chover hoje à tarde.");
        assistant.reasoning = Some("analisei o céu".into());
        assistant.token_count = Some(33);
        st.append(&a_id, &assistant).unwrap();
        let mut tool = msg(Role::Tool, "resultado da ferramenta");
        tool.tool_name = Some("shell".into());
        st.append(&a_id, &tool).unwrap();
        st.append(&a_id, &msg(Role::System, "nota do sistema"))
            .unwrap();
    }

    // GET session: summary + messages (chronological, camelCase, null fields).
    let (s, detail) = env.get(&format!("/v1/sessions/{a_id}?limit=200"));
    assert_eq!(s, 200, "{detail}");
    assert_eq!(detail["session"]["id"], a_id);
    assert_eq!(detail["session"]["preview"], "Vai chover hoje à tarde.");
    assert_eq!(detail["session"]["messageCount"], 4);
    let messages = detail["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    let roles: Vec<&str> = messages
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, vec!["user", "assistant", "tool", "system"]);
    assert_eq!(messages[0]["content"], "Qual a previsão do tempo?");
    assert!(messages[0]["reasoning"].is_null());
    assert!(messages[0]["toolName"].is_null());
    assert!(messages[0]["toolCalls"].is_null());
    assert!(messages[0]["tokenCount"].is_null());
    assert!(messages[0]["createdAt"].as_i64().unwrap() > 0);
    assert!(messages[0]["id"].as_i64().unwrap() > 0);
    assert_eq!(messages[1]["reasoning"], "analisei o céu");
    assert_eq!(messages[1]["tokenCount"], 33);
    assert_eq!(messages[2]["toolName"], "shell");
    for m in messages {
        for key in [
            "id",
            "role",
            "content",
            "createdAt",
            "reasoning",
            "toolName",
            "toolCalls",
            "tokenCount",
        ] {
            assert!(m.get(key).is_some(), "MessageView sem {key}: {m}");
        }
        assert!(m.get("tool_name").is_none() && m.get("created_at").is_none());
    }

    // `limit` returns the newest N messages, still in chronological order.
    let (s, detail) = env.get(&format!("/v1/sessions/{a_id}?limit=2"));
    assert_eq!(s, 200);
    let roles: Vec<&str> = detail["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, vec!["tool", "system"]);
    let (s, e) = env.get(&format!("/v1/sessions/{a_id}?limit=abc"));
    assert_error(s, &e, 400, "bad_request");
    let (s, e) = env.get("/v1/sessions/nao-existe");
    assert_error(s, &e, 404, "not_found");

    // List: ordered by updatedAt desc; A was touched last by the appended messages.
    let (s, list) = env.get("/v1/sessions?limit=50");
    assert_eq!(s, 200, "{list}");
    assert_eq!(list["total"], 4);
    let ids: Vec<&str> = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![a_id.as_str(), d_id.as_str(), c_id.as_str(), b_id.as_str()]
    );
    let first = &list["sessions"][0];
    assert_eq!(first["preview"], "Vai chover hoje à tarde.");
    assert_eq!(first["messageCount"], 4);
    assert_eq!(first["model"], "mock:modelo-x");
    assert_eq!(first["workspace"], ws2_text);
    assert_eq!(first["running"], false);

    // query: title OR last text, case-insensitive, accent-preserving.
    let check_query = |q: &str, expected: Vec<&str>| {
        let (s, r) = env.get(&format!("/v1/sessions?query={q}"));
        assert_eq!(s, 200, "{r}");
        let got: Vec<String> = r["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(got, expected, "query={q}: {r}");
        assert_eq!(r["total"], expected.len(), "query={q}: {r}");
    };
    check_query("chover", vec![a_id.as_str()]); // last assistant text
    check_query("MINHA", vec![a_id.as_str()]); // title, case-insensitive
    check_query("nova%20conversa", vec![d_id.as_str(), b_id.as_str()]); // titles, newest first
    check_query("previs%C3%A3o", vec![]); // only in an older message, not the last text nor title
    check_query("inexistente-xyz", vec![]);
    let (s, all) = env.get("/v1/sessions?query=");
    assert_eq!(s, 200);
    assert_eq!(all["total"], 4, "query vazia = todas");

    // Pagination: total is the full match count, sessions the requested slice.
    let (s, page) = env.get("/v1/sessions?limit=1&offset=1");
    assert_eq!(s, 200);
    assert_eq!(page["total"], 4);
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(page["sessions"][0]["id"], d_id);
    let (s, page) = env.get("/v1/sessions?limit=10&offset=10");
    assert_eq!(s, 200);
    assert_eq!(page["total"], 4);
    assert_eq!(page["sessions"], json!([]));
    let (s, page) = env.get("/v1/sessions?limit=2&offset=9&query=nova");
    assert_eq!(s, 200);
    assert_eq!(page["total"], 2);
    assert_eq!(page["sessions"], json!([]));
    let (s, e) = env.get("/v1/sessions?limit=abc");
    assert_error(s, &e, 400, "bad_request");
    let (s, e) = env.get("/v1/sessions?offset=xyz");
    assert_error(s, &e, 400, "bad_request");

    // Subagent sessions are omitted everywhere.
    let sub = {
        let st = Store::open(env.root.join("zerith.db")).unwrap();
        st.create_session("Sessão interna de subagente", SessionSource::Subagent)
            .unwrap()
    };
    let (s, list) = env.get("/v1/sessions?limit=50");
    assert_eq!(s, 200);
    assert_eq!(list["total"], 4);
    assert!(list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|x| x["id"] != sub.id.as_str()));
    let (s, e) = env.get(&format!("/v1/sessions/{}", sub.id));
    assert_error(s, &e, 404, "not_found");
    let (s, e) = env.post(
        &format!("/v1/sessions/{}/turns", sub.id),
        json!({"text": "oi"}),
    );
    assert_error(s, &e, 404, "not_found");

    // PATCH: present non-empty fields are applied; empty/blank ones are ignored.
    let (s, patched) = env.patch(
        &format!("/v1/sessions/{b_id}"),
        json!({"title": "  Título novo  ", "model": "mock:outro-modelo"}),
    );
    assert_eq!(s, 200, "{patched}");
    assert_eq!(patched["session"]["title"], "Título novo");
    assert_eq!(patched["session"]["model"], "mock:outro-modelo");
    let (s, same) = env.patch(
        &format!("/v1/sessions/{b_id}"),
        json!({"title": "   ", "model": ""}),
    );
    assert_eq!(s, 200);
    assert_eq!(same["session"]["title"], "Título novo");
    assert_eq!(same["session"]["model"], "mock:outro-modelo");
    let (s, e) = env.patch(&format!("/v1/sessions/{b_id}"), json!({"title": 7}));
    assert_error(s, &e, 400, "bad_request");
    let (s, e) = env.patch("/v1/sessions/nao-existe", json!({"title": "x"}));
    assert_error(s, &e, 404, "not_found");
    let long_patch = "P".repeat(200);
    let (s, patched) = env.patch(
        &format!("/v1/sessions/{c_id}"),
        json!({"title": long_patch}),
    );
    assert_eq!(s, 200);
    assert_eq!(
        patched["session"]["title"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        120
    );

    // DELETE removes the session and its messages.
    let (s, ok) = env.delete(&format!("/v1/sessions/{a_id}"));
    assert_eq!((s, ok), (200, json!({"ok": true})));
    let (s, e) = env.get(&format!("/v1/sessions/{a_id}"));
    assert_error(s, &e, 404, "not_found");
    let (s, e) = env.delete(&format!("/v1/sessions/{a_id}"));
    assert_error(s, &e, 404, "not_found");
    {
        let st = Store::open(env.root.join("zerith.db")).unwrap();
        assert_eq!(st.message_count(&a_id).unwrap(), 0);
    }
    let (s, list) = env.get("/v1/sessions?limit=50");
    assert_eq!(s, 200);
    assert_eq!(list["total"], 3);
    assert!(list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|x| x["id"] != a_id.as_str()));

    // Session workspace resolution (used by the real engine for every turn):
    // the session's own folder, else the default, reporting a folder that is gone.
    {
        let st = Store::open(env.root.join("zerith.db")).unwrap();
        let default = env.workspace.clone();
        // A session with its own existing folder runs there.
        let with_folder = st
            .create_session("com pasta", SessionSource::Native)
            .unwrap();
        st.set_workspace(&with_folder.id, &ws2_text).unwrap();
        let (ws, gone) = zerith_mobile::engine::session_workspace(&st, &with_folder.id, &default);
        assert_eq!(ws, std::path::PathBuf::from(&ws2_text));
        assert_eq!(gone, None);
        // b was created without a workspace -> backend default, no warning.
        let (ws, gone) = zerith_mobile::engine::session_workspace(&st, &b_id, &default);
        assert_eq!(ws, default);
        assert_eq!(gone, None);
        // A session without a saved folder also runs in the default.
        let fresh = st
            .create_session("sem pasta", SessionSource::Native)
            .unwrap();
        let (ws, gone) = zerith_mobile::engine::session_workspace(&st, &fresh.id, &default);
        assert_eq!(ws, default);
        assert_eq!(gone, None);
        // A saved folder that no longer exists falls back to the default and is reported.
        let vanished = env.dir.path().join("pasta-que-sumiu");
        std::fs::create_dir_all(&vanished).unwrap();
        st.set_workspace(&fresh.id, &vanished.to_string_lossy())
            .unwrap();
        std::fs::remove_dir_all(&vanished).unwrap();
        let (ws, gone) = zerith_mobile::engine::session_workspace(&st, &fresh.id, &default);
        assert_eq!(ws, default);
        assert_eq!(gone, Some(vanished));
    }
}

// ---------------------------------------------------------------------------
// Turn lifecycle: 202 + burst of events + terminal + persisted views
// ---------------------------------------------------------------------------

fn full_event_script() -> Arc<dyn zerith_mobile::TurnExecutor> {
    mock(|job, _io, emit| {
        let st = Store::open(job.root.join("zerith.db")).unwrap();
        let user_id = st
            .append(&job.session_id, &NewMessage::new(Role::User, &job.text))
            .unwrap();
        let answer = if job.text.starts_with("Olá mundo") {
            emit("delta", json!({"text": "Resposta "}));
            emit("delta", json!({"text": "final"}));
            emit("reasoning", json!({"text": "pensando"}));
            emit("step", json!({"n": 1}));
            emit(
                "tool_call",
                json!({"id": "c1", "name": "shell", "args": "{\"cmd\":\"echo oi\"}"}),
            );
            emit(
                "tool_progress",
                json!({"toolCallId": "c1", "tool": "shell", "chunk": "oi\n"}),
            );
            emit(
                "tool_result",
                json!({"id": "c1", "name": "shell", "ok": true, "preview": "oi\n"}),
            );
            emit("notice", json!({"text": "aviso para a pessoa"}));
            emit(
                "usage",
                json!({"input": 100, "output": 20, "cacheRead": 3, "cacheWrite": 4, "ttftMs": 250, "window": 200000}),
            );
            emit(
                "route",
                json!({"accountId": "mock", "provider": "mock", "model": "mock-model", "attempts": 1}),
            );
            emit(
                "token_saved",
                json!({"tool": "shell", "beforeBytes": 5000, "afterBytes": 800}),
            );
            emit("compacted", json!({"before": 9000, "after": 1200}));
            emit(
                "tasks",
                json!({"items": [{"id": 5, "sessionId": job.session_id, "subject": "testar", "description": "rodar testes", "status": "in_progress", "blocks": [], "blockedBy": [], "createdAt": 1, "updatedAt": 2}]}),
            );
            emit(
                "subagent",
                json!({"id": "a1", "name": "pesquisa", "state": "running", "summary": "lendo", "model": "mock-model"}),
            );
            emit(
                "subagent_change",
                json!({"id": "a1", "change": {"path": "src/lib.rs"}}),
            );
            emit("steered", json!({"text": "mais uma coisa"}));
            emit("skills_loaded", json!({"names": ["deploy"]}));
            "Resposta final".to_string()
        } else {
            emit("delta", json!({"text": format!("Eco: {}", job.text)}));
            format!("Eco: {}", job.text)
        };
        let mid = st
            .append(&job.session_id, &NewMessage::new(Role::Assistant, &answer))
            .unwrap();
        ExecOutcome::Done(report(job, &answer, mid, Some(user_id)))
    })
}

#[test]
fn turn_events_shapes_and_real_report() {
    let env = TestEnv::start(full_event_script());
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();
    assert_eq!(session["title"], "Nova conversa");

    let (tid, accepted) = env.start_turn(&sid, json!({"text": "  Olá mundo\nsegunda linha  "}));
    assert_eq!(accepted["sessionId"], sid);
    assert!(
        accepted["userMessageId"].is_null(),
        "202 ainda não conhece o id da mensagem: {accepted}"
    );
    assert_eq!(accepted["turnId"], tid);
    assert!(
        tid.len() >= 24 && tid.len() <= 32,
        "turnId fora do contrato: {tid}"
    );
    assert!(tid
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

    // Events may all have happened before the client opens the stream: after=0
    // replays the local buffer from seq 1.
    let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events?after=0"), None);
    let frames = sse.collect_until_terminal();
    let expected = [
        "delta",
        "delta",
        "reasoning",
        "step",
        "tool_call",
        "tool_progress",
        "tool_result",
        "notice",
        "usage",
        "route",
        "token_saved",
        "compacted",
        "tasks",
        "subagent",
        "subagent_change",
        "steered",
        "skills_loaded",
        "done",
    ];
    assert_stream_shape(&frames, &expected);
    // The stream closes after the terminal event.
    assert!(
        sse.next_frame().is_none(),
        "SSE deveria fechar depois do terminal"
    );

    let by = |kind: &str| {
        frames
            .iter()
            .find(|f| f.event == kind)
            .unwrap_or_else(|| panic!("evento {kind} ausente"))
    };
    assert_eq!(by("delta").data, json!({"text": "Resposta "}));
    assert_eq!(by("reasoning").data, json!({"text": "pensando"}));
    assert_eq!(by("step").data, json!({"n": 1}));
    assert_eq!(
        by("tool_call").data,
        json!({"id": "c1", "name": "shell", "args": "{\"cmd\":\"echo oi\"}"})
    );
    assert_eq!(
        by("tool_progress").data,
        json!({"toolCallId": "c1", "tool": "shell", "chunk": "oi\n"})
    );
    assert_eq!(
        by("tool_result").data,
        json!({"id": "c1", "name": "shell", "ok": true, "preview": "oi\n"})
    );
    assert_eq!(by("notice").data, json!({"text": "aviso para a pessoa"}));
    assert_eq!(
        by("usage").data,
        json!({"input": 100, "output": 20, "cacheRead": 3, "cacheWrite": 4, "ttftMs": 250, "window": 200000})
    );
    assert_eq!(
        by("route").data,
        json!({"accountId": "mock", "provider": "mock", "model": "mock-model", "attempts": 1})
    );
    assert_eq!(
        by("token_saved").data,
        json!({"tool": "shell", "beforeBytes": 5000, "afterBytes": 800})
    );
    assert_eq!(by("compacted").data, json!({"before": 9000, "after": 1200}));
    assert_eq!(by("tasks").data["items"][0]["sessionId"], sid);
    assert_eq!(by("tasks").data["items"][0]["blockedBy"], json!([]));
    assert_eq!(by("tasks").data["items"][0]["createdAt"], 1);
    assert_eq!(
        by("subagent").data,
        json!({"id": "a1", "name": "pesquisa", "state": "running", "summary": "lendo", "model": "mock-model"})
    );
    assert_eq!(
        by("subagent_change").data,
        json!({"id": "a1", "change": {"path": "src/lib.rs"}})
    );
    assert_eq!(by("steered").data, json!({"text": "mais uma coisa"}));
    assert_eq!(by("skills_loaded").data, json!({"names": ["deploy"]}));

    // done: every contract field, from the real report.
    let done = &by("done").data;
    for key in [
        "turnId",
        "sessionId",
        "messageId",
        "userMessageId",
        "text",
        "promptTokens",
        "completionTokens",
        "cacheReadTokens",
        "cacheWriteTokens",
        "savedTokens",
        "modelUsed",
        "accountId",
        "stopReason",
    ] {
        assert!(done.get(key).is_some(), "done sem {key}: {done}");
    }
    assert_eq!(done["turnId"], tid);
    assert_eq!(done["sessionId"], sid);
    assert_eq!(done["text"], "Resposta final");
    assert_eq!(done["promptTokens"], 120);
    assert_eq!(done["completionTokens"], 30);
    assert_eq!(done["cacheReadTokens"], 5);
    assert_eq!(done["cacheWriteTokens"], 2);
    assert_eq!(done["savedTokens"], 7);
    assert_eq!(done["modelUsed"], "mock-model");
    assert_eq!(done["accountId"], "mock");
    assert_eq!(done["stopReason"], "done");
    let message_id = done["messageId"].as_i64().expect("messageId persistido");
    let user_message_id = done["userMessageId"]
        .as_i64()
        .expect("userMessageId persistido");
    assert!(user_message_id < message_id);

    // GET /v1/turns/:id recovers the same state after the stream is gone.
    let (s, view) = env.get(&format!("/v1/turns/{tid}"));
    assert_eq!(s, 200, "{view}");
    assert_eq!(view["turnId"], tid);
    assert_eq!(view["sessionId"], sid);
    assert_eq!(view["state"], "done");
    assert_eq!(view["report"], *done);
    assert!(view["error"].is_null());
    let started = view["startedAt"].as_i64().unwrap();
    let ended = view["endedAt"].as_i64().unwrap();
    assert!(started > 0 && ended >= started);
    let (s, e) = env.get("/v1/turns/nao-existe");
    assert_error(s, &e, 404, "not_found");

    // The first user message named the conversation (first line, trimmed).
    let (s, detail) = env.get(&format!("/v1/sessions/{sid}"));
    assert_eq!(s, 200, "{detail}");
    assert_eq!(detail["session"]["title"], "Olá mundo");
    assert_eq!(detail["session"]["messageCount"], 2);
    assert_eq!(detail["session"]["preview"], "Resposta final");
    assert_eq!(detail["session"]["running"], false);
    let msgs = detail["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["id"], user_message_id);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[0]["content"], "Olá mundo\nsegunda linha");
    assert_eq!(msgs[1]["id"], message_id);
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["content"], "Resposta final");

    // A second turn on the same conversation: the title is no longer a placeholder.
    let (tid2, _) = env.start_turn(&sid, json!({"text": "Outra pergunta"}));
    let frames2 = env
        .open_sse(&format!("/v1/turns/{tid2}/events"), None)
        .collect_until_terminal();
    assert_stream_shape(&frames2, &["delta", "done"]);
    assert_eq!(frames2[1].data["text"], "Eco: Outra pergunta");
    let (_, detail) = env.get(&format!("/v1/sessions/{sid}"));
    assert_eq!(
        detail["session"]["title"], "Olá mundo",
        "título automático só na primeira mensagem"
    );
    assert_eq!(detail["session"]["messageCount"], 4);
    let view2 = env.get(&format!("/v1/turns/{tid2}")).1;
    assert_eq!(view2["state"], "done");
}

#[test]
fn auto_title_only_for_placeholder_titles_and_first_user_message() {
    let env = TestEnv::start(full_event_script());

    // Explicit title: never overwritten.
    let named = env.create_session(json!({"title": "Minha conversa"}));
    let named_id = named["id"].as_str().unwrap().to_string();
    let (t1, _) = env.start_turn(&named_id, json!({"text": "Assunto novo\nresto"}));
    env.wait_done(&t1);
    assert_eq!(
        env.get(&format!("/v1/sessions/{named_id}")).1["session"]["title"],
        "Minha conversa"
    );

    // "untitled" (CLI style) is a placeholder too, and a long first line is cut at 60 chars.
    let untitled = {
        let st = Store::open(env.root.join("zerith.db")).unwrap();
        st.create_session("untitled", SessionSource::Native)
            .unwrap()
    };
    let line = "A".repeat(80);
    let (t2, _) = env.start_turn(
        &untitled.id,
        json!({"text": format!("\n\n  {line}  \nsegunda")}),
    );
    env.wait_done(&t2);
    let title = env.get(&format!("/v1/sessions/{}", untitled.id)).1["session"]["title"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        title,
        "A".repeat(60),
        "primeira linha, até 60 chars: {title:?}"
    );

    // A placeholder session that already has a user message is not renamed later.
    let existing = {
        let st = Store::open(env.root.join("zerith.db")).unwrap();
        let s = st
            .create_session("Nova conversa", SessionSource::Native)
            .unwrap();
        st.append(&s.id, &msg(Role::User, "mensagem antiga"))
            .unwrap();
        s
    };
    let (t3, _) = env.start_turn(&existing.id, json!({"text": "mensagem nova"}));
    let view = env.wait_done(&t3);
    assert_eq!(view["state"], "done", "{view}");
    assert_eq!(
        env.get(&format!("/v1/sessions/{}", existing.id)).1["session"]["title"],
        "Nova conversa"
    );
}

// ---------------------------------------------------------------------------
// One active turn per session
// ---------------------------------------------------------------------------

struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            open: Mutex::new(false),
            cv: Condvar::new(),
        })
    }
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }
    fn wait(&self, what: &str) {
        let g = self.open.lock().unwrap();
        let (g, _) = self
            .cv
            .wait_timeout_while(g, Duration::from_secs(10), |o| !*o)
            .unwrap();
        assert!(*g, "timeout esperando {what}");
    }
}

#[test]
fn one_active_turn_per_session_conflicts_and_recovery() {
    let gate = Gate::new();
    let g = gate.clone();
    let exec = mock(move |job, _io, emit| {
        emit("delta", json!({"text": "trabalhando"}));
        if job.text == "primeiro" {
            g.wait("a liberação do turno");
        }
        emit("delta", json!({"text": " pronto"}));
        ExecOutcome::Done(report(job, "pronto", 9, None))
    });
    let env = TestEnv::start(exec);
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();

    let (tid, _) = env.start_turn(&sid, json!({"text": "primeiro"}));

    // A second turn on the same session is refused, naming the active turn.
    let (s, e) = env.post(
        &format!("/v1/sessions/{sid}/turns"),
        json!({"text": "segundo"}),
    );
    assert_error(s, &e, 409, "turn_in_progress");
    assert_eq!(e["activeTurnId"], tid, "{e}");
    // The session cannot be removed while its turn runs.
    let (s, e) = env.delete(&format!("/v1/sessions/{sid}"));
    assert_error(s, &e, 409, "turn_in_progress");
    assert_eq!(e["activeTurnId"], tid);
    // Listing flags the session as running.
    let (s, list) = env.get("/v1/sessions?limit=10");
    assert_eq!(s, 200);
    assert_eq!(list["sessions"][0]["id"], sid);
    assert_eq!(list["sessions"][0]["running"], true);
    // Another session is not blocked.
    let other = env.create_session(json!({}));
    let other_id = other["id"].as_str().unwrap().to_string();
    let (other_tid, _) = env.start_turn(&other_id, json!({"text": "outra sessão"}));
    env.wait_done(&other_tid);
    // The first turn is still running while the other finished.
    assert_eq!(env.get(&format!("/v1/turns/{tid}")).1["state"], "running");

    gate.release();
    let view = env.wait_done(&tid);
    assert_eq!(view["state"], "done", "{view}");
    assert_eq!(view["report"]["text"], "pronto");
    let (s, list) = env.get("/v1/sessions?limit=10");
    assert_eq!(s, 200);
    let row = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == sid.as_str())
        .unwrap();
    assert_eq!(row["running"], false);

    // Once finished, a new turn is accepted; and the session can be deleted.
    let (tid2, _) = env.start_turn(&sid, json!({"text": "segundo"}));
    env.wait_done(&tid2);
    let (s, ok) = env.delete(&format!("/v1/sessions/{sid}"));
    assert_eq!((s, ok), (200, json!({"ok": true})));
}

#[test]
fn a_repeated_client_request_id_runs_a_single_turn() {
    let gate = Gate::new();
    let g = gate.clone();
    let exec = mock(move |job, _io, _emit| {
        g.wait("a liberação do turno");
        ExecOutcome::Done(report(job, "pronto", 1, None))
    });
    let env = TestEnv::start(exec);
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();
    let ask = |text: &str, id: &str| {
        env.post(
            &format!("/v1/sessions/{sid}/turns"),
            json!({"text": text, "clientRequestId": id}),
        )
    };

    let (s, first) = ask("liberar ONT", "r1");
    assert_eq!(s, 202, "{first}");
    assert_eq!(first["clientRequestId"], "r1");
    // Asked again while it runs: the same turn, not a 409 and not a second run.
    let (s, again) = ask("liberar ONT", "r1");
    assert_eq!((s, &again["turnId"]), (202, &first["turnId"]), "{again}");
    // Another request is still refused while the first runs.
    let (s, e) = ask("outra coisa", "r2");
    assert_error(s, &e, 409, "turn_in_progress");

    gate.release();
    let tid = first["turnId"].as_str().unwrap();
    env.wait_done(tid);
    // And after it finished.
    let (s, late) = ask("liberar ONT", "r1");
    assert_eq!((s, &late["turnId"]), (202, &first["turnId"]), "{late}");
    assert_eq!(env.hub.started_turns(), 1);
}

// ---------------------------------------------------------------------------
// Cross-device active turn lease (Desktop window + mobile connector)
// ---------------------------------------------------------------------------

#[test]
fn desktop_active_turn_blocks_mobile_and_shows_running() {
    let env = TestEnv::start(fast_turn_script());
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();

    // O Desktop (outro processo) reserva o turno no mesmo SQLite.
    let st = Store::open(env.root.join("zerith.db")).unwrap();
    assert!(st
        .claim_active_turn(&sid, "desktop-42-1", "desktop")
        .unwrap()
        .is_none());

    // O celular não inicia um segundo turno paralelo na mesma conversa.
    let (s, e) = env.post(
        &format!("/v1/sessions/{sid}/turns"),
        json!({"text": "enviado enquanto o PC responde"}),
    );
    assert_error(s, &e, 409, "turn_in_progress");
    assert!(
        e.get("activeTurnId").is_none(),
        "turno do PC não tem stream no hub mobile: {e}"
    );
    assert!(e["error"].as_str().unwrap().contains("no PC"), "{e}");

    // A lista e o detalhe informam que a sessão está rodando.
    let (s, list) = env.get("/v1/sessions?limit=10");
    assert_eq!(s, 200);
    let row = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == sid.as_str())
        .unwrap();
    assert_eq!(row["running"], true);
    let (s, detail) = env.get(&format!("/v1/sessions/{sid}"));
    assert_eq!(s, 200);
    assert_eq!(detail["session"]["running"], true);

    // E a sessão não pode ser removida enquanto o PC executa.
    let (s, e) = env.delete(&format!("/v1/sessions/{sid}"));
    assert_error(s, &e, 409, "turn_in_progress");

    // Quando o PC libera, o celular consegue enviar e o lease é limpo ao fim.
    st.release_active_turn(&sid, "desktop-42-1").unwrap();
    let (tid, _) = env.start_turn(&sid, json!({"text": "agora sim"}));
    env.wait_done(&tid);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let active = Store::open(env.root.join("zerith.db"))
            .unwrap()
            .active_turn(&sid)
            .unwrap();
        if active.is_none() || std::time::Instant::now() >= deadline {
            assert!(
                active.is_none(),
                "lease mobile deveria ser liberado: {active:?}"
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---------------------------------------------------------------------------
// Events before the client opens the SSE stream; replay after/Last-Event-ID
// ---------------------------------------------------------------------------

fn fast_turn_script() -> Arc<dyn zerith_mobile::TurnExecutor> {
    mock(|job, _io, emit| {
        emit("step", json!({"n": 1}));
        emit("delta", json!({"text": "um "}));
        emit("delta", json!({"text": "dois "}));
        emit("delta", json!({"text": "três"}));
        ExecOutcome::Done(report(job, "um dois três", 3, Some(2)))
    })
}

#[test]
fn events_before_sse_opens_and_replay_variants() {
    let env = TestEnv::start(fast_turn_script());
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();

    let (tid, _) = env.start_turn(&sid, json!({"text": "conte até três"}));
    // Wait until the turn ended BEFORE opening any stream: every event is in
    // the local buffer already.
    let view = env.wait_done(&tid);
    assert_eq!(view["state"], "done");
    let (s, _) = env.get("/v1/connector");
    assert_eq!(s, 200, "diagnóstico local disponível");

    let kinds = ["step", "delta", "delta", "delta", "done"];

    // after=0 (and no after at all) = full replay, then the stream closes.
    for path in [
        format!("/v1/turns/{tid}/events?after=0"),
        format!("/v1/turns/{tid}/events"),
    ] {
        let mut sse = env.open_sse(&path, None);
        let frames = sse.collect_until_terminal();
        assert_stream_shape(&frames, &kinds);
        assert_eq!(frames[0].data, json!({"n": 1}));
        assert_eq!(frames[1].data, json!({"text": "um "}));
        assert_eq!(frames[2].data, json!({"text": "dois "}));
        assert_eq!(frames[3].data, json!({"text": "três"}));
        assert_eq!(frames[4].data["text"], "um dois três");
        assert_eq!(frames[4].data["messageId"], 3);
        assert_eq!(frames[4].data["userMessageId"], 2);
        assert!(
            sse.next_frame().is_none(),
            "stream fecha depois do terminal"
        );
    }

    // ?after=2 -> only seq 3..5.
    let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events?after=2"), None);
    let frames = sse.collect_until_terminal();
    assert_eq!(
        frames.iter().map(|f| f.id).collect::<Vec<_>>(),
        vec![3, 4, 5]
    );
    assert_eq!(
        frames.iter().map(|f| f.event.as_str()).collect::<Vec<_>>(),
        vec!["delta", "delta", "done"]
    );
    assert!(sse.next_frame().is_none());

    // Last-Event-ID header alone -> replay after that id.
    let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events"), Some("3"));
    let frames = sse.collect_until_terminal();
    assert_eq!(frames.iter().map(|f| f.id).collect::<Vec<_>>(), vec![4, 5]);
    assert_eq!(frames[0].data, json!({"text": "três"}));
    assert!(sse.next_frame().is_none());

    // ?after= wins over Last-Event-ID.
    let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events?after=1"), Some("3"));
    let frames = sse.collect_to_eof();
    assert_eq!(
        frames.iter().map(|f| f.id).collect::<Vec<_>>(),
        vec![2, 3, 4, 5]
    );
    assert!(frames.last().unwrap().is_terminal());

    // after >= last seq of a finished turn: clean empty 200 stream that closes.
    for after in [5u64, 6, 99] {
        let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events?after={after}"), None);
        assert!(
            sse.next_frame().is_none(),
            "after={after} não deveria reenviar nada"
        );
    }

    // Invalid after -> 400 bad_request; unknown turn -> 404 stream_not_found.
    let raw = env.raw(&format!(
        "GET /v1/turns/{tid}/events?after=abc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
    ));
    assert!(raw.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{raw}");
    assert!(raw.contains("\"code\":\"bad_request\""), "{raw}");
    assert!(
        !raw.to_ascii_lowercase().contains("access-control-"),
        "{raw}"
    );
    let raw = env.raw("GET /v1/turns/desconhecido/events HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 404 Not Found\r\n"), "{raw}");
    assert!(raw.contains("\"code\":\"stream_not_found\""), "{raw}");
    assert!(raw.contains("\"error\":"), "{raw}");
    let raw = env.raw(&format!(
        "GET /v1/turns/{tid}/events?after=-1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
    ));
    assert!(raw.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{raw}");
}

#[test]
fn sse_follows_a_running_turn_from_any_cursor_and_survives_client_disconnect() {
    // Script controlled by channels: emits "a", waits for `release1`, emits
    // "b", waits for `release2`, finishes. Two turns use it with separate gates.
    struct Ctl {
        started: mpsc::Sender<String>,
        release1: Mutex<mpsc::Receiver<()>>,
        release2: Mutex<mpsc::Receiver<()>>,
        counter: Mutex<usize>,
    }
    let (started_tx, started_rx) = mpsc::channel::<String>();
    let (r1_tx, r1_rx) = mpsc::channel::<()>();
    let (r2_tx, r2_rx) = mpsc::channel::<()>();
    let ctl = Arc::new(Ctl {
        started: started_tx,
        release1: Mutex::new(r1_rx),
        release2: Mutex::new(r2_rx),
        counter: Mutex::new(0),
    });
    let c = ctl.clone();
    let exec = mock(move |job, _io, emit| {
        let n = {
            let mut c = c.counter.lock().unwrap();
            *c += 1;
            *c
        };
        emit("delta", json!({"text": "a"}));
        c.started.send(job.turn_id.clone()).unwrap();
        c.release1
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .expect("release1");
        emit("delta", json!({"text": "b"}));
        if job.text == "turno 2" {
            c.release2
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .expect("release2");
        }
        let text = format!("fim{n}");
        ExecOutcome::Done(report(job, &text, n as i64, None))
    });
    let env = TestEnv::start(exec);
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();

    // --- Turn 1: connect while running with after=1 (waiting for new events),
    // then read the rest as they are produced.
    let (t1, _) = env.start_turn(&sid, json!({"text": "turno 1"}));
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        t1
    );
    // The first event already exists; `after=1` means "only what comes next".
    let mut sse = env.open_sse(&format!("/v1/turns/{t1}/events?after=1"), None);
    r1_tx.send(()).unwrap();
    let mut frames = Vec::new();
    frames.extend(sse.collect_until_terminal());
    assert_eq!(frames.iter().map(|f| f.id).collect::<Vec<_>>(), vec![2, 3]);
    assert_eq!(frames[0].event, "delta");
    assert_eq!(frames[0].data, json!({"text": "b"}));
    assert_eq!(frames[1].event, "done");
    assert_eq!(frames[1].data["text"], "fim1");
    assert!(sse.next_frame().is_none());
    assert_eq!(env.wait_done(&t1)["state"], "done");

    // --- Turn 2: open the SSE stream (after=0), read the first event, drop
    // the connection mid-turn, let the turn finish, then resume with after=1.
    let (t2, _) = env.start_turn(&sid, json!({"text": "turno 2"}));
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        t2
    );
    let mut sse = env.open_sse(&format!("/v1/turns/{t2}/events?after=0"), None);
    let first = sse.next_frame().expect("primeiro evento");
    assert_eq!(
        (first.id, first.event.as_str(), &first.data),
        (1, "delta", &json!({"text": "a"}))
    );
    drop(sse); // client goes away mid-turn
    r1_tx.send(()).unwrap();
    r2_tx.send(()).unwrap();
    let view = env.wait_done(&t2);
    assert_eq!(
        view["state"], "done",
        "a desconexão do SSE não pode quebrar o turno: {view}"
    );
    assert_eq!(view["report"]["text"], "fim2");
    // Resume from the last id the client saw.
    let mut sse = env.open_sse(&format!("/v1/turns/{t2}/events?after=1"), None);
    let frames = sse.collect_until_terminal();
    assert_eq!(frames.iter().map(|f| f.id).collect::<Vec<_>>(), vec![2, 3]);
    assert_eq!(
        frames.iter().map(|f| f.event.as_str()).collect::<Vec<_>>(),
        vec!["delta", "done"]
    );
    assert_eq!(frames[0].data, json!({"text": "b"}));
    assert_eq!(frames[1].data["text"], "fim2");
    // And the resume through Last-Event-ID gives the same tail.
    let mut sse = env.open_sse(&format!("/v1/turns/{t2}/events"), Some("1"));
    let frames = sse.collect_until_terminal();
    assert_eq!(frames.iter().map(|f| f.id).collect::<Vec<_>>(), vec![2, 3]);
}

// ---------------------------------------------------------------------------
// Approvals, questions, steering, cancel (through the real HTTP handlers)
// ---------------------------------------------------------------------------

#[test]
fn approval_blocks_until_answered_and_maps_every_decision() {
    let (obs, rx) = RecordingObserver::new();
    let rx = Arc::new(Mutex::new(rx));
    let script_rx = rx.clone();
    let exec = mock(move |job, _io, emit| {
        emit("delta", json!({"text": "vou executar"}));
        emit(
            "approval",
            json!({"id": 7, "tool": "shell", "summary": "apagar arquivo temporário", "always": "shell(rm *)"}),
        );
        let got = script_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .expect("resposta de aprovação não chegou ao turno");
        assert_eq!(
            got,
            Observed::Approval {
                id: 7,
                decision: "allow_session".into()
            }
        );
        emit(
            "tool_call",
            json!({"id": "c1", "name": "shell", "args": "{\"cmd\":\"rm arquivo.tmp\"}"}),
        );
        emit(
            "tool_result",
            json!({"id": "c1", "name": "shell", "ok": true, "preview": "removido"}),
        );
        ExecOutcome::Done(report(job, "feito", 21, Some(20)))
    });
    let env = TestEnv::with_observer(exec, obs);
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();
    let (tid, _) = env.start_turn(&sid, json!({"text": "apague o temporário"}));

    // Read the stream up to the approval card; the turn is blocked there.
    let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events"), None);
    let mut frames = Vec::new();
    loop {
        let f = sse.next_frame().expect("stream terminou antes do approval");
        let is_approval = f.event == "approval";
        frames.push(f);
        if is_approval {
            break;
        }
    }
    assert_eq!(
        frames.iter().map(|f| f.event.as_str()).collect::<Vec<_>>(),
        vec!["delta", "approval"]
    );
    assert_eq!(
        frames[1].data,
        json!({"id": 7, "tool": "shell", "summary": "apagar arquivo temporário", "always": "shell(rm *)"})
    );
    // Blocked: still running, no report, no end time.
    let (s, view) = env.get(&format!("/v1/turns/{tid}"));
    assert_eq!(s, 200);
    assert_eq!(view["state"], "running");
    assert!(view["report"].is_null());
    assert!(view["endedAt"].is_null());
    assert!(view["error"].is_null());
    // Give the turn a moment to prove it does not finish by itself.
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(env.get(&format!("/v1/turns/{tid}")).1["state"], "running");

    // Invalid answers are refused before reaching the turn.
    for bad in [
        json!({"approvalId": 7, "decision": "maybe"}),
        json!({"approvalId": 7}),
        json!({"decision": "allow"}),
        json!({"approvalId": "sete", "decision": "allow"}),
        json!({"approvalId": 7, "decision": 1}),
    ] {
        let (s, e) = env.post(&format!("/v1/turns/{tid}/approvals"), bad.clone());
        assert_error(s, &e, 400, "bad_request");
    }
    let (s, e) = env.post(
        "/v1/turns/nao-existe/approvals",
        json!({"approvalId": 7, "decision": "allow"}),
    );
    assert_error(s, &e, 404, "not_found");
    // Nothing was delivered to the turn yet, so it is still blocked.
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(env.get(&format!("/v1/turns/{tid}")).1["state"], "running");

    // The real answer unblocks it: allow_session -> Approval::AllowSession.
    let (s, body) = env.post(
        &format!("/v1/turns/{tid}/approvals"),
        json!({"approvalId": 7, "decision": "allow_session"}),
    );
    assert_eq!((s, body), (200, json!({"ok": true})));

    frames.extend(sse.collect_until_terminal());
    assert_stream_shape(
        &frames,
        &["delta", "approval", "tool_call", "tool_result", "done"],
    );
    let view = env.wait_done(&tid);
    assert_eq!(view["state"], "done", "{view}");
    assert_eq!(view["report"]["text"], "feito");
    // The decision that reached the turn was the mapped one.
    // (asserted inside the script; a mismatch would have failed the turn)

    // After the turn ended the approval is moot: ok:false, HTTP 200.
    let (s, body) = env.post(
        &format!("/v1/turns/{tid}/approvals"),
        json!({"approvalId": 7, "decision": "allow"}),
    );
    assert_eq!((s, body), (200, json!({"ok": false})));
    let (s, body) = env.post(
        &format!("/v1/turns/{tid}/approvals"),
        json!({"approvalId": 7, "decision": "deny"}),
    );
    assert_eq!((s, body), (200, json!({"ok": false})));
}

/// Runs a one-approval turn and returns `(env, turn_id, accepted_body)` after
/// the approval event is known to be pending; used to test each decision.
fn approval_roundtrip(decision: &'static str, expected: Observed) -> (TestEnv, String) {
    let (obs, rx) = RecordingObserver::new();
    let rx = Arc::new(Mutex::new(rx));
    let script_rx = rx.clone();
    let exec = mock(move |job, _io, emit| {
        emit(
            "approval",
            json!({"id": 11, "tool": "write_file", "summary": "gravar arquivo", "always": null}),
        );
        let got = script_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .expect("resposta de aprovação");
        assert_eq!(got, expected);
        ExecOutcome::Done(report(job, "decidido", 5, None))
    });
    let env = TestEnv::with_observer(exec, obs);
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();
    let (tid, _) = env.start_turn(&sid, json!({"text": "grave o arquivo"}));
    // Wait until the approval is pending: poll the approval endpoint? There is
    // no "pending" query; the stream tells us. Read frames on a thread and
    // wait until the approval event has been seen.
    let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events"), None);
    let f = sse.next_frame().expect("stream terminou antes do approval");
    assert_eq!(f.event, "approval");
    assert_eq!(
        f.data["always"],
        Value::Null,
        "sempre: null quando não oferecido"
    );
    let (s, body) = env.post(
        &format!("/v1/turns/{tid}/approvals"),
        json!({"approvalId": 11, "decision": decision}),
    );
    assert_eq!((s, body), (200, json!({"ok": true})));
    let rest = sse.collect_until_terminal();
    assert_eq!(rest.last().unwrap().event, "done");
    let view = env.wait_done(&tid);
    assert_eq!(view["state"], "done", "{view}");
    (env, tid)
}

#[test]
fn approval_decisions_map_to_the_runtime_enum() {
    let cases: [(&'static str, Observed); 4] = [
        (
            "allow",
            Observed::Approval {
                id: 11,
                decision: "allow".into(),
            },
        ),
        (
            "allow_session",
            Observed::Approval {
                id: 11,
                decision: "allow_session".into(),
            },
        ),
        (
            "allow_project",
            Observed::Approval {
                id: 11,
                decision: "allow_project".into(),
            },
        ),
        (
            "deny",
            Observed::Approval {
                id: 11,
                decision: "deny".into(),
            },
        ),
    ];
    for (decision, expected) in cases {
        let (_env, tid) = approval_roundtrip(decision, expected);
        let (s, body) = _env.post(
            &format!("/v1/turns/{tid}/approvals"),
            json!({"approvalId": 11, "decision": "allow"}),
        );
        assert_eq!(
            (s, body),
            (200, json!({"ok": false})),
            "decisão {decision}: depois do fim é ok:false"
        );
    }
}

#[test]
fn question_blocks_until_answered_with_answers_verbatim() {
    let (obs, rx) = RecordingObserver::new();
    let rx = Arc::new(Mutex::new(rx));
    let script_rx = rx.clone();
    let exec = mock(move |job, _io, emit| {
        emit(
            "question",
            json!({"id": 42, "questions": [
                {"question": "Qual banco?", "header": "Banco", "options": [{"label": "SQLite", "description": "local"}, {"label": "Postgres", "description": "servidor"}], "multiSelect": false},
                {"question": "Quais extras?", "header": "Extras", "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}], "multiSelect": true}
            ]}),
        );
        let got = script_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .expect("respostas da pergunta");
        assert_eq!(
            got,
            Observed::Question {
                id: 42,
                answers: vec!["SQLite".into(), "A, B".into()]
            }
        );
        emit("notice", json!({"text": "respostas recebidas"}));
        ExecOutcome::Done(report(job, "com as respostas", 31, None))
    });
    let env = TestEnv::with_observer(exec, obs);
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();
    let (tid, _) = env.start_turn(&sid, json!({"text": "pergunte-me"}));

    let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events"), None);
    let mut frames = Vec::new();
    loop {
        let f = sse.next_frame().expect("stream terminou antes da pergunta");
        let is_question = f.event == "question";
        frames.push(f);
        if is_question {
            break;
        }
    }
    assert_eq!(frames.len(), 1);
    let q = &frames[0].data;
    assert_eq!(q["id"], 42);
    assert_eq!(q["questions"].as_array().unwrap().len(), 2);
    assert_eq!(q["questions"][0]["header"], "Banco");
    assert_eq!(q["questions"][0]["multiSelect"], false);
    assert_eq!(
        q["questions"][0]["options"][0],
        json!({"label": "SQLite", "description": "local"})
    );
    assert_eq!(q["questions"][1]["multiSelect"], true);
    // Still blocked, still running.
    std::thread::sleep(Duration::from_millis(60));
    let view = env.get(&format!("/v1/turns/{tid}")).1;
    assert_eq!(view["state"], "running");
    assert!(view["report"].is_null());

    // Malformed answers never reach the turn.
    for bad in [
        json!({"questionId": 42}),
        json!({"questionId": 42, "answers": "SQLite"}),
        json!({"questionId": 42, "answers": [1, 2]}),
        json!({"answers": ["SQLite"]}),
        json!({"questionId": "x", "answers": ["SQLite"]}),
    ] {
        let (s, e) = env.post(&format!("/v1/turns/{tid}/questions"), bad.clone());
        assert_error(s, &e, 400, "bad_request");
    }
    let (s, e) = env.post(
        "/v1/turns/nao-existe/questions",
        json!({"questionId": 42, "answers": ["x"]}),
    );
    assert_error(s, &e, 404, "not_found");
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(env.get(&format!("/v1/turns/{tid}")).1["state"], "running");

    let (s, body) = env.post(
        &format!("/v1/turns/{tid}/questions"),
        json!({"questionId": 42, "answers": ["SQLite", "A, B"]}),
    );
    assert_eq!((s, body), (200, json!({"ok": true})));
    frames.extend(sse.collect_until_terminal());
    assert_stream_shape(&frames, &["question", "notice", "done"]);
    let view = env.wait_done(&tid);
    assert_eq!(view["state"], "done", "{view}");
    assert_eq!(view["report"]["text"], "com as respostas");

    // Expired / finished question: HTTP 200 ok:false.
    let (s, body) = env.post(
        &format!("/v1/turns/{tid}/questions"),
        json!({"questionId": 42, "answers": ["SQLite", "A, B"]}),
    );
    assert_eq!((s, body), (200, json!({"ok": false})));
}

#[test]
fn steer_reaches_the_running_turn_and_fails_softly_when_late() {
    let (obs, rx) = RecordingObserver::new();
    let rx = Arc::new(Mutex::new(rx));
    let script_rx = rx.clone();
    let exec = mock(move |job, _io, emit| {
        emit("delta", json!({"text": "início"}));
        let got = script_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .expect("steer não chegou");
        assert_eq!(
            got,
            Observed::Steer {
                text: "pare com isso".into()
            }
        );
        emit("steered", json!({"text": "pare com isso"}));
        ExecOutcome::Done(report(job, "steer aplicado", 41, None))
    });
    let env = TestEnv::with_observer(exec, obs);
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();
    let (tid, _) = env.start_turn(&sid, json!({"text": "faça algo longo"}));

    let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events"), None);
    let first = sse.next_frame().expect("delta inicial");
    assert_eq!(
        (first.event.as_str(), &first.data),
        ("delta", &json!({"text": "início"}))
    );

    // Invalid bodies.
    for bad in [json!({}), json!({"text": "   "}), json!({"text": 3})] {
        let (s, e) = env.post(&format!("/v1/turns/{tid}/steer"), bad.clone());
        assert_error(s, &e, 400, "bad_request");
    }
    let (s, e) = env.post("/v1/turns/nao-existe/steer", json!({"text": "oi"}));
    assert_error(s, &e, 404, "not_found");

    let (s, body) = env.post(
        &format!("/v1/turns/{tid}/steer"),
        json!({"text": "  pare com isso  "}),
    );
    assert_eq!((s, body), (202, json!({"ok": true})));

    let rest = sse.collect_until_terminal();
    assert_eq!(
        rest.iter()
            .map(|f| (f.event.as_str(), f.id))
            .collect::<Vec<_>>(),
        vec![("steered", 2), ("done", 3)]
    );
    let view = env.wait_done(&tid);
    assert_eq!(view["state"], "done", "{view}");
    assert_eq!(view["report"]["text"], "steer aplicado");

    // Late steer: 202 ok:false (the turn no longer listens).
    let (s, body) = env.post(
        &format!("/v1/turns/{tid}/steer"),
        json!({"text": "tarde demais"}),
    );
    assert_eq!((s, body), (202, json!({"ok": false})));
}

#[test]
fn cancel_stops_the_running_turn_and_is_idempotent() {
    let (obs, rx) = RecordingObserver::new();
    let exec = mock(move |job, io, emit| {
        emit("delta", json!({"text": "trabalhando"}));
        if job.text != "faça algo longo" {
            // The replacement turn after the cancellation finishes normally.
            return ExecOutcome::Done(report(job, "feito", 2, None));
        }
        // The hub's Cancel token is the runtime's cooperative token: the mock
        // polls it exactly like the provider loop does.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !io.cancel.is_cancelled() {
            if Instant::now() > deadline {
                return ExecOutcome::Done(report(job, "não cancelou", 1, None));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        emit("notice", json!({"text": "cancelando..."}));
        ExecOutcome::Cancelled
    });
    let env = TestEnv::with_observer(exec, obs);
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();
    let (tid, _) = env.start_turn(&sid, json!({"text": "faça algo longo"}));

    let mut sse = env.open_sse(&format!("/v1/turns/{tid}/events"), None);
    let first = sse.next_frame().expect("delta");
    assert_eq!(first.event, "delta");
    assert_eq!(first.data, json!({"text": "trabalhando"}));
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(env.get(&format!("/v1/turns/{tid}")).1["state"], "running");

    // Cancel the running turn: ok:true; state is the live snapshot.
    let (s, body) = env.post(&format!("/v1/turns/{tid}/cancel"), json!({}));
    assert_eq!(s, 200, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert!(
        matches!(body["state"].as_str(), Some("running" | "cancelled")),
        "{body}"
    );
    // The observer saw the cancel signal.
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Observed::Cancel
    );

    let rest = sse.collect_until_terminal();
    assert_eq!(
        rest.iter().map(|f| f.event.as_str()).collect::<Vec<_>>(),
        vec!["notice", "cancelled"]
    );
    assert_eq!(rest[1].data, json!({"turnId": tid, "sessionId": sid}));
    let cancelled = &rest[1].data;
    assert!(cancelled.get("message").is_none() && cancelled.get("text").is_none());

    // Terminal state is cancelled, exactly once; the session is free again.
    let view = env.wait_done(&tid);
    assert_eq!(view["state"], "cancelled", "{view}");
    assert!(view["report"].is_null());
    assert!(view["error"].is_null());
    assert!(view["endedAt"].as_i64().unwrap() >= view["startedAt"].as_i64().unwrap());
    let frames = env
        .open_sse(&format!("/v1/turns/{tid}/events?after=0"), None)
        .collect_to_eof();
    assert_stream_shape(&frames, &["delta", "notice", "cancelled"]);
    assert_eq!(
        env.get("/v1/sessions?limit=10").1["sessions"][0]["running"],
        false
    );

    // Idempotent: cancelling a finished turn is a 200 with ok:false.
    let (s, body) = env.post(&format!("/v1/turns/{tid}/cancel"), json!({}));
    assert_eq!((s, body), (200, json!({"ok": false, "state": "cancelled"})));
    let (s, e) = env.post("/v1/turns/nao-existe/cancel", json!({}));
    assert_error(s, &e, 404, "not_found");

    // A cancelled turn does not hold the session: a new turn starts and works.
    let (t2, _) = env.start_turn(&sid, json!({"text": "de novo"}));
    env.wait_done(&t2);
}

#[test]
fn late_cancel_after_the_turn_finished_is_ok_false_and_state_done() {
    let env = TestEnv::start(fast_turn_script());
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();
    let (tid, _) = env.start_turn(&sid, json!({"text": "rápido"}));
    env.wait_done(&tid);
    let (s, body) = env.post(&format!("/v1/turns/{tid}/cancel"), json!({}));
    assert_eq!((s, body), (200, json!({"ok": false, "state": "done"})));
    // The terminal stays done: no cancelled event was appended.
    let frames = env
        .open_sse(&format!("/v1/turns/{tid}/events?after=0"), None)
        .collect_to_eof();
    assert_eq!(frames.iter().filter(|f| f.event == "done").count(), 1);
    assert_eq!(frames.iter().filter(|f| f.event == "cancelled").count(), 0);
}

// ---------------------------------------------------------------------------
// Failed turns, panics: always exactly one readable terminal
// ---------------------------------------------------------------------------

#[test]
fn failed_and_panicking_turns_publish_one_readable_terminal() {
    let env = TestEnv::start(mock(|job, _io, emit| match job.text.as_str() {
        "falhe" => {
            ExecOutcome::Failed("O provedor recusou a requisição: créditos esgotados".into())
        }
        "pânico" => {
            emit("delta", json!({"text": "antes do colapso"}));
            panic!("colapso interno de teste")
        }
        _ => ExecOutcome::Done(report(job, "ok", 1, None)),
    }));
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();

    // Readable provider error -> failed event + state failed + error field.
    let (t_fail, _) = env.start_turn(&sid, json!({"text": "falhe"}));
    let frames = env
        .open_sse(&format!("/v1/turns/{t_fail}/events"), None)
        .collect_until_terminal();
    assert_stream_shape(&frames, &["failed"]);
    assert_eq!(frames[0].data["turnId"], t_fail);
    assert_eq!(frames[0].data["sessionId"], sid);
    let message = frames[0].data["message"].as_str().unwrap().to_string();
    assert_eq!(
        message,
        "O provedor recusou a requisição: créditos esgotados"
    );
    let view = env.wait_done(&t_fail);
    assert_eq!(view["state"], "failed", "{view}");
    assert!(view["report"].is_null());
    assert_eq!(view["error"], message);
    assert!(view["endedAt"].is_number());
    // A failed turn no longer accepts answers or steering.
    assert_eq!(
        env.post(
            &format!("/v1/turns/{t_fail}/approvals"),
            json!({"approvalId": 1, "decision": "allow"})
        )
        .1,
        json!({"ok": false})
    );
    assert_eq!(
        env.post(
            &format!("/v1/turns/{t_fail}/questions"),
            json!({"questionId": 1, "answers": ["x"]})
        )
        .1,
        json!({"ok": false})
    );
    assert_eq!(
        env.post(&format!("/v1/turns/{t_fail}/steer"), json!({"text": "oi"})),
        (202, json!({"ok": false}))
    );
    assert_eq!(
        env.post(&format!("/v1/turns/{t_fail}/cancel"), json!({})),
        (200, json!({"ok": false, "state": "failed"}))
    );

    // A panicking executor is caught: the events emitted before it survive and
    // the turn still ends with exactly one `failed` (never stuck "running").
    let (t_panic, _) = env.start_turn(&sid, json!({"text": "pânico"}));
    let frames = env
        .open_sse(&format!("/v1/turns/{t_panic}/events"), None)
        .collect_until_terminal();
    assert_stream_shape(&frames, &["delta", "failed"]);
    assert_eq!(frames[0].data, json!({"text": "antes do colapso"}));
    let message = frames[1].data["message"].as_str().unwrap();
    assert!(
        message.contains("Erro interno ao executar o turno"),
        "{message}"
    );
    assert!(message.contains("colapso interno de teste"), "{message}");
    let view = env.wait_done(&t_panic);
    assert_eq!(view["state"], "failed", "{view}");
    assert_eq!(view["error"], message);
    assert!(view["report"].is_null());
    // No second terminal was recorded.
    let all = env
        .open_sse(&format!("/v1/turns/{t_panic}/events?after=0"), None)
        .collect_to_eof();
    assert_eq!(all.iter().filter(|f| f.is_terminal()).count(), 1);
    assert_eq!(all.len(), 2);

    // The session is released after a failure: the next turn runs normally.
    let (t_ok, _) = env.start_turn(&sid, json!({"text": "funcione"}));
    let frames = env
        .open_sse(&format!("/v1/turns/{t_ok}/events"), None)
        .collect_until_terminal();
    assert_stream_shape(&frames, &["done"]);
    let view = env.wait_done(&t_ok);
    assert_eq!(view["state"], "done");
    assert_eq!(view["report"]["text"], "ok");
    assert!(view["error"].is_null());
    assert_eq!(
        env.get("/v1/sessions?limit=10").1["sessions"][0]["running"],
        false
    );
}

// ---------------------------------------------------------------------------
// Request validation, mode/model/reasoningEffort plumbing
// ---------------------------------------------------------------------------

#[test]
fn turn_request_validation_never_starts_a_turn() {
    let env = TestEnv::start(mock(|job, _io, emit| {
        emit("delta", json!({"text": "ok"}));
        ExecOutcome::Done(report(job, "ok", 1, None))
    }));
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();
    let path = format!("/v1/sessions/{sid}/turns");

    // Every invalid body is a structured 400 bad_request and starts no turn.
    for body in [
        json!({}),
        json!({"text": "  "}),
        json!({"text": 42}),
        json!({"text": null}),
        json!({"text": "x".repeat(100_001)}),
        json!({"text": "oi", "mode": "bypass"}),
        json!({"text": "oi", "mode": "bypassPermissions"}),
        json!({"text": "oi", "mode": "dontAsk"}),
        json!({"text": "oi", "mode": "auto"}),
        json!({"text": "oi", "mode": 3}),
        json!({"text": "oi", "reasoningEffort": "extreme"}),
        json!({"text": "oi", "reasoningEffort": 2}),
        json!({"text": "oi", "model": 5}),
    ] {
        let (s, e) = env.post(&path, body.clone());
        assert_error(s, &e, 400, "bad_request");
    }
    let (_, e) = env.post(&path, json!({"text": "oi", "mode": "bypass"}));
    assert!(
        e["error"].as_str().unwrap().contains("bypass")
            || e["error"].as_str().unwrap().contains("modo"),
        "{e}"
    );
    let (s, e) = env.post_text(&path, "{quebrado");
    assert_error(s, &e, 400, "bad_request");
    let (s, e) = env.post("/v1/sessions/nao-existe/turns", json!({"text": "oi"}));
    assert_error(s, &e, 404, "not_found");

    // None of the invalid requests started a turn.
    assert_eq!(env.hub.started_turns(), 0);
    let (_, list) = env.get("/v1/sessions?limit=10");
    assert_eq!(list["sessions"][0]["running"], false);
    assert_eq!(list["sessions"][0]["messageCount"], 0);
    assert_eq!(env.get("/v1/turns/qualquer").0, 404);

    // The 100 000-char limit is inclusive.
    let max_text = "x".repeat(100_000);
    let (s, resp) = env.post(&path, json!({"text": max_text}));
    assert_eq!(s, 202, "{resp}");
    let view = env.wait_done(resp["turnId"].as_str().unwrap());
    assert_eq!(view["state"], "done");
}

#[test]
fn mode_model_and_reasoning_effort_reach_the_engine() {
    #[derive(Debug, Clone, PartialEq)]
    struct Seen {
        model: String,
        mode: zerith_security::Mode,
        reasoning: Option<String>,
    }
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
    let rec = seen.clone();
    let exec = mock(move |job, _io, emit| {
        rec.lock().unwrap().push(Seen {
            model: job.model.clone(),
            mode: job.mode,
            reasoning: job.reasoning_effort.clone(),
        });
        emit("delta", json!({"text": "ok"}));
        ExecOutcome::Done(report(job, "ok", 1, None))
    });
    let env = TestEnv::start(exec);
    // Real settings in the temp data root: main_model + project-less defaults.
    std::fs::write(
        env.root.join("settings.toml"),
        "model = \"modelo-do-settings\"\n[routing]\nmain_model = \"mock:modelo-padrao\"\n",
    )
    .unwrap();
    let session = env.create_session(json!({}));
    let sid = session["id"].as_str().unwrap().to_string();

    // bootstrap advertises the configured default.
    let (s, b) = env.get("/v1/bootstrap");
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["defaultModel"], "mock:modelo-padrao");
    assert_eq!(b["models"][0]["id"], "mock:modelo-padrao");
    assert_eq!(b["models"][0]["isDefault"], true);
    // No account named "mock": the prefix is not stripped and the label keeps
    // the raw spec instead of guessing.
    assert_eq!(b["models"][0]["label"], "mock:modelo-padrao");
    assert_eq!(b["models"][0]["provider"], "Zerith");

    let run = |body: Value| -> Seen {
        let (tid, _) = env.start_turn(&sid, body);
        assert_eq!(env.wait_done(&tid)["state"], "done");
        seen.lock().unwrap().pop().expect("turno executado")
    };

    // `Policy::from_settings` on the default settings uses the workspace-write
    // preset, which means AcceptEdits (the contract's "workspace-write vira
    // default/acceptEdits conforme Policy").
    let s = run(json!({"text": "um"}));
    assert_eq!(s.model, "mock:modelo-padrao");
    assert_eq!(
        s.mode,
        zerith_security::Mode::AcceptEdits,
        "sem [permissions]: preset padrão -> acceptEdits"
    );
    assert_eq!(s.reasoning, None);
    let s = run(json!({"text": "dois", "model": "mock:outro", "reasoningEffort": "low"}));
    assert_eq!(s.model, "mock:outro");
    assert_eq!(s.reasoning.as_deref(), Some("low"));
    // Allowed modes pass through unchanged.
    for (raw, mode) in [
        ("default", zerith_security::Mode::Default),
        ("acceptEdits", zerith_security::Mode::AcceptEdits),
        ("plan", zerith_security::Mode::Plan),
    ] {
        let s = run(json!({"text": "modo", "mode": raw, "reasoningEffort": "high"}));
        assert_eq!(s.mode, mode, "mode={raw}");
        assert_eq!(s.reasoning.as_deref(), Some("high"));
    }
    // Empty/null optional fields behave as absent.
    let s = run(json!({"text": "nulos", "model": null, "mode": null, "reasoningEffort": null}));
    assert_eq!(s.model, "mock:modelo-padrao");
    assert_eq!(s.mode, zerith_security::Mode::AcceptEdits);
    assert_eq!(s.reasoning, None);

    // Configured permissions: absent mode follows `permissions.default_mode`.
    std::fs::write(
        env.root.join("settings.toml"),
        "model = \"modelo-do-settings\"\n[routing]\nmain_model = \"mock:modelo-padrao\"\n[permissions]\ndefault_mode = \"plan\"\n",
    )
    .unwrap();
    let s = run(json!({"text": "configurado"}));
    assert_eq!(
        s.mode,
        zerith_security::Mode::Plan,
        "modo ausente segue as permissões configuradas"
    );
    // ... but an explicit request still wins.
    let s = run(json!({"text": "explícito", "mode": "default"}));
    assert_eq!(s.mode, zerith_security::Mode::Default);

    // A configuration that would bypass is clamped: the phone never runs bypass.
    std::fs::write(
        env.root.join("settings.toml"),
        "model = \"modelo-do-settings\"\n[routing]\nmain_model = \"mock:modelo-padrao\"\n[permissions]\ndefault_mode = \"bypassPermissions\"\n",
    )
    .unwrap();
    let s = run(json!({"text": "sem bypass"}));
    assert_ne!(
        s.mode,
        zerith_security::Mode::Bypass,
        "modo ausente nunca vira bypass"
    );
    assert_eq!(s.mode, zerith_security::Mode::Default);
    // And asking for it explicitly is refused, not clamped.
    let (s2, e) = env.post(
        &format!("/v1/sessions/{sid}/turns"),
        json!({"text": "bypass", "mode": "bypass"}),
    );
    assert_error(s2, &e, 400, "bad_request");
}

// ---------------------------------------------------------------------------
// HTTP limits and malformed requests
// ---------------------------------------------------------------------------

#[test]
fn http_body_limits_and_parser_errors_are_json_with_cors() {
    let env = TestEnv::start(fast_turn_script());

    // Content-Length above 4 MiB is refused before reading the body.
    let raw = env.raw("POST /v1/sessions HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 4194305\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 413 "), "{raw}");
    assert!(
        raw.contains("\"code\":\"bad_request\"") && raw.contains("\"error\":"),
        "{raw}"
    );
    assert!(
        !raw.to_ascii_lowercase().contains("access-control-"),
        "{raw}"
    );

    // Chunked bodies are not supported (closed parser).
    let raw = env.raw(
        "POST /v1/sessions HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
    );
    assert!(raw.starts_with("HTTP/1.1 501 "), "{raw}");
    assert!(raw.contains("\"code\":\"bad_request\""), "{raw}");

    // Garbage request line / unsupported version.
    let raw = env.raw("ISTO NÃO É HTTP\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 400 "), "{raw}");
    let raw = env.raw("GET /v1/health HTTP/2.0\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(raw.starts_with("HTTP/1.1 505 "), "{raw}");

    // A body under the limit works normally.
    let big_title = "B".repeat(1000);
    let (s, resp) = env.post("/v1/sessions", json!({"title": big_title}));
    assert_eq!(s, 201, "{resp}");
    assert_eq!(
        resp["session"]["title"].as_str().unwrap().chars().count(),
        120
    );

    // Bad JSON on a route that requires an object stays a structured error.
    let (s, e) = env.post_text("/v1/sessions", "[1,2,3]");
    assert_error(s, &e, 400, "bad_request");
    let (s, e) = env.post_text("/v1/pairing", "lixo");
    // pairing ignores the body (sem body no contrato); sem conector -> 503.
    assert_error(s, &e, 503, "gateway_unavailable");
}
