//! End-to-end test of the gateway connector against a fake local gateway: the
//! PC long-polls, runs forwarded commands concurrently against its real local
//! API, answers each with `/agent/respond`, and publishes every turn event (in
//! order, with the terminal guaranteed) to `/agent/events`. Also covers
//! reconnect/backoff, 409-on-terminal, bad token handling and pairing.
//!
//! NOTE: `FakeGateway::state()` returns a `MutexGuard`. Never hold one across
//! another `fake.state()` / `response_json()` call or across `conn.stop()`:
//! the fake gateway's handler threads need the same mutex to answer the
//! connector, and the connector threads must be able to finish before joining.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::fake_gateway::{FakeGateway, FakeState};
use common::*;
use serde_json::{json, Value};
use zerith_mobile::engine::ExecOutcome;
use zerith_mobile::gateway::{start_connector, ConnectorOptions};
use zerith_sessions::{NewMessage, Role, Store};

const TOKEN: &str = "gw-secret-agent-token-0123456789";

/// The scripted turn used by the gateway tests: emits a few events and
/// persists the user + assistant messages like the real engine does, so the
/// forwarded `GET /v1/sessions...` commands see a realistic conversation.
fn connector_script() -> Arc<dyn zerith_mobile::TurnExecutor> {
    mock(|job, _io, emit| {
        emit("delta", json!({"text": "Olá "}));
        emit("delta", json!({"text": "do conector"}));
        emit(
            "tool_call",
            json!({"id": "tc1", "name": "echo", "args": "{\"texto\":\"oi\"}"}),
        );
        emit(
            "tool_result",
            json!({"id": "tc1", "name": "echo", "ok": true, "preview": "oi"}),
        );
        let st = Store::open(job.root.join("zerith.db")).unwrap();
        let uid = st
            .append(&job.session_id, &NewMessage::new(Role::User, &job.text))
            .unwrap();
        let mid = st
            .append(
                &job.session_id,
                &NewMessage::new(Role::Assistant, "Olá do conector"),
            )
            .unwrap();
        ExecOutcome::Done(report(job, "Olá do conector", mid, Some(uid)))
    })
}

fn fast_options() -> ConnectorOptions {
    ConnectorOptions {
        wait_ms: 500,
        poll_backoff_ms: 60,
        poll_backoff_max_ms: 200,
        event_backoff_ms: 40,
        event_backoff_max_ms: 160,
        idle_pause_ms: 15,
    }
}

fn gateway_env(fake: &FakeGateway, token: &str) -> TestEnv {
    let fake_url = fake.url.clone();
    let token = token.to_string();
    TestEnv::with(connector_script(), None, move |c| {
        c.gateway = Some(fake_url.clone());
        c.token = Some(token.clone());
        c.name = Some("PC-Conector".into());
    })
}

fn wait_until(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return;
        }
        if Instant::now() > deadline {
            panic!("timeout esperando {what}");
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Locks the fake state, runs `f`, releases the lock. Keeps guards scoped.
fn with_state<T>(fake: &FakeGateway, f: impl FnOnce(&FakeState) -> T) -> T {
    let g = fake.state();
    f(&g)
}

fn response_json(fake: &FakeGateway, id: &str) -> (u16, Value) {
    let (status, body) = with_state(fake, |st| {
        let r = st.responds.get(id).unwrap_or_else(|| {
            panic!(
                "comando {id} não foi respondido; respondidos: {:?}",
                st.responds.keys().collect::<Vec<_>>()
            )
        });
        (r.status, r.body.clone())
    });
    let parsed = if body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&body).unwrap_or(Value::Null)
    };
    (status, parsed)
}

fn base64url_decode(input: &str) -> Vec<u8> {
    let val = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a' + 26) as u32,
            b'0'..=b'9' => (c - b'0' + 52) as u32,
            b'-' => 62,
            b'_' => 63,
            _ => panic!("caractere base64url inválido: {}", c as char),
        }
    };
    let mut out = Vec::new();
    for chunk in input.as_bytes().chunks(4) {
        let mut n = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            n |= val(*b) << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    out
}

fn bearer(token: &str) -> Option<String> {
    Some(format!("Bearer {token}"))
}

fn command_ids(fake: &FakeGateway) -> Vec<String> {
    with_state(fake, |st| {
        let expected = [
            "c-health",
            "c-create",
            "c-start",
            "c-get-turn",
            "c-get-session",
            "c-list",
            "c-steer-late",
            "c-patch",
            "c-delete",
        ];
        expected
            .iter()
            .filter(|id| st.responds.contains_key(**id))
            .map(|id| id.to_string())
            .collect()
    })
}

#[test]
fn connector_polls_executes_commands_answers_and_publishes_events_in_order() {
    let fake = FakeGateway::start(TOKEN, "");
    let env = gateway_env(&fake, TOKEN);
    {
        let mut st = fake.state();
        st.workspace = env.workspace.to_string_lossy().into_owned();
        // Reconnect/backoff exercise: one failed poll before the first
        // connection, two more after it is online (offline -> reconnect).
        st.fail_first_polls = 1;
        st.fail_after_connect = 2;
        // Two event publications fail with 503 before being accepted: the
        // publisher must retry them in order without losing or duplicating any.
        st.fail_event_attempts = 2;
    }

    let mut conn = start_connector(&env.hub, &env.base, fast_options()).expect("iniciar conector");

    // The whole scripted flow: health + create -> start turn -> events incl.
    // terminal -> get turn/session/list + late steer -> patch -> delete.
    wait_until(
        "o fluxo completo do conector",
        Duration::from_secs(25),
        || {
            with_state(&fake, |st| {
                st.responds.contains_key("c-delete") && st.terminals.values().any(|k| k == "done")
            })
        },
    );
    // Let the connector settle one more successful poll so `online` is true and
    // pending events were drained.
    wait_until(
        "o conector ficar online com a outbox vazia",
        Duration::from_secs(10),
        || {
            let info = env.hub.connector.snapshot();
            info.online && env.hub.outbox.as_ref().is_some_and(|o| o.is_empty())
        },
    );
    let info = env.hub.connector.snapshot();
    assert!(info.configured);
    assert!(info.online, "conector deveria estar online: {info:?}");
    assert_eq!(info.gateway.as_deref(), Some(fake.url.as_str()));
    assert_eq!(info.agent_name, "PC-Conector");
    assert_eq!(
        info.last_error, None,
        "erro deveria ter sido limpo ao reconectar: {info:?}"
    );
    assert!(info.last_ok_at.is_some());
    // Consecutive `delta` chunks may be coalesced into 1 HTTP POST, leaving at
    // least delta + tool_call + tool_result + done = 4 delivered events.
    assert!(
        info.events_sent >= 4,
        "eventos entregues: {}",
        info.events_sent
    );
    assert!(info.reconnects >= 1, "houve offline -> online: {info:?}");

    // ---- Authentication: every agent route used the Bearer token, nothing failed auth.
    let (auth_failures, polls, poll_auths, respond_auths, event_auths) = with_state(&fake, |st| {
        (
            st.auth_failures,
            st.polls,
            st.poll_auths.clone(),
            st.respond_auths.clone(),
            st.event_auths.clone(),
        )
    });
    assert_eq!(auth_failures, 0);
    assert!(polls >= 5, "polls: {polls}");
    assert!(poll_auths
        .iter()
        .all(|a| a.as_deref() == bearer(TOKEN).as_deref()));
    assert!(!respond_auths.is_empty());
    assert!(respond_auths
        .iter()
        .all(|a| a.as_deref() == bearer(TOKEN).as_deref()));
    assert!(!event_auths.is_empty());
    assert!(event_auths
        .iter()
        .all(|a| a.as_deref() == bearer(TOKEN).as_deref()));

    // ---- Every scripted command was answered through /agent/respond.
    assert_eq!(
        command_ids(&fake),
        vec![
            "c-health",
            "c-create",
            "c-start",
            "c-get-turn",
            "c-get-session",
            "c-list",
            "c-steer-late",
            "c-patch",
            "c-delete"
        ]
    );

    // c-health: GET /v1/health relayed as JSON with 200.
    let (status, health) = response_json(&fake, "c-health");
    assert_eq!(status, 200);
    assert_eq!(health["ok"], true);
    assert_eq!(health["name"], "Zerith");
    assert_eq!(health["protocol"], 1);
    let headers = with_state(&fake, |st| st.responds["c-health"].headers.clone());
    assert!(
        headers.as_object().unwrap().contains_key("content-type"),
        "headers: {headers}"
    );
    assert!(
        headers["content-type"]
            .as_str()
            .unwrap()
            .contains("application/json"),
        "{headers}"
    );
    for k in headers.as_object().unwrap().keys() {
        assert!(
            k == "content-type" || k == "cache-control" || k.starts_with("x-zerith-"),
            "header não permitido no respond: {k}"
        );
    }
    assert!(
        headers.get("authorization").is_none(),
        "o respond nunca leva Authorization: {headers}"
    );

    // c-create: POST /v1/sessions created the session in the real local DB.
    let (status, created) = response_json(&fake, "c-create");
    assert_eq!(status, 201, "{created}");
    let session = &created["session"];
    let sid = session["id"].as_str().expect("session.id").to_string();
    assert_eq!(session["title"], "Sessão via gateway");
    assert_eq!(session["source"], "native");
    assert_eq!(
        session["workspace"],
        env.workspace.to_string_lossy().as_ref()
    );
    assert_eq!(session["running"], false);
    assert_eq!(session["messageCount"], 0);
    assert_eq!(
        with_state(&fake, |st| st.created_session_id.clone()).as_deref(),
        Some(sid.as_str())
    );

    // c-start: POST turns answered 202 immediately with a hex turn id.
    let (status, accepted) = response_json(&fake, "c-start");
    assert_eq!(status, 202, "{accepted}");
    let tid = accepted["turnId"].as_str().expect("turnId").to_string();
    assert_eq!(accepted["sessionId"], sid);
    assert!(accepted["userMessageId"].is_null());
    assert_eq!(tid.len(), 32);
    assert_eq!(
        with_state(&fake, |st| st.started_turn_id.clone()).as_deref(),
        Some(tid.as_str())
    );

    // c-get-turn: the report is the real done payload.
    let (status, view) = response_json(&fake, "c-get-turn");
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["turnId"], tid);
    assert_eq!(view["sessionId"], sid);
    assert_eq!(view["state"], "done");
    assert!(view["error"].is_null());
    assert!(view["endedAt"].as_i64().unwrap() >= view["startedAt"].as_i64().unwrap());
    assert_eq!(view["report"]["text"], "Olá do conector");
    assert_eq!(view["report"]["turnId"], tid);
    assert_eq!(view["report"]["sessionId"], sid);
    assert_eq!(view["report"]["modelUsed"], "mock-model");
    assert_eq!(view["report"]["accountId"], "mock");
    assert_eq!(view["report"]["promptTokens"], 120);
    let message_id = view["report"]["messageId"].as_i64().unwrap();
    let user_message_id = view["report"]["userMessageId"].as_i64().unwrap();

    // c-get-session: user + assistant messages persisted, in order.
    let (status, detail) = response_json(&fake, "c-get-session");
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["session"]["id"], sid);
    assert_eq!(detail["session"]["messageCount"], 2);
    assert_eq!(detail["session"]["preview"], "Olá do conector");
    let msgs = detail["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["id"], user_message_id);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[0]["content"], "olá pelo gateway");
    assert_eq!(msgs[1]["id"], message_id);
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["content"], "Olá do conector");

    // c-list: the new session shows up in the real listing.
    let (status, list) = response_json(&fake, "c-list");
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["total"], 1);
    assert_eq!(list["sessions"][0]["id"], sid);
    assert_eq!(list["sessions"][0]["title"], "Sessão via gateway");
    assert_eq!(list["sessions"][0]["preview"], "Olá do conector");
    assert_eq!(list["sessions"][0]["messageCount"], 2);
    assert_eq!(list["sessions"][0]["running"], false);

    // c-steer-late: after the terminal, steer is a soft 202 {ok:false}.
    let (status, late) = response_json(&fake, "c-steer-late");
    assert_eq!((status, late), (202, json!({"ok": false})));

    // c-patch: rename through the forwarded PATCH.
    let (status, patched) = response_json(&fake, "c-patch");
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["session"]["title"], "Renomeada pelo gateway");
    assert_eq!(patched["session"]["messageCount"], 2);

    // c-delete: DELETE removes the session and its messages.
    let (status, deleted) = response_json(&fake, "c-delete");
    assert_eq!((status, deleted), (200, json!({"ok": true})));
    let (s, gone) = env.get(&format!("/v1/sessions/{sid}"));
    assert_error(s, &gone, 404, "not_found");

    // ---- Events: every local event reached /agent/events in seq order, exactly
    // once as accepted, with the terminal guaranteed last.
    let (events, attempts, terminal_marker) = with_state(&fake, |st| {
        (
            st.events
                .iter()
                .map(|e| {
                    (
                        e.turn_id.clone(),
                        e.kind.clone(),
                        e.seq,
                        e.data.clone(),
                        e.auth.clone(),
                    )
                })
                .collect::<Vec<_>>(),
            st.event_attempts
                .iter()
                .map(|a| (a.kind.clone(), a.accepted))
                .collect::<Vec<_>>(),
            st.terminals.get(&tid).cloned(),
        )
    });
    let kinds: Vec<&str> = events.iter().map(|(_, k, _, _, _)| k.as_str()).collect();
    assert!(
        (4..=5).contains(&kinds.len()),
        "esperava 1..=2 deltas + tool_call + tool_result + done: {events:?}"
    );
    let split = kinds.len() - 3;
    assert_eq!(
        &kinds[split..],
        ["tool_call", "tool_result", "done"],
        "{events:?}"
    );
    assert!(kinds[..split].iter().all(|k| *k == "delta"), "{events:?}");
    let seqs: Vec<u64> = events.iter().map(|(_, _, s, _, _)| *s).collect();
    let expected_seqs: Vec<u64> = (1..=events.len() as u64).collect();
    assert_eq!(
        seqs, expected_seqs,
        "seq do gateway é crescente e começa em 1"
    );
    assert!(
        events.iter().all(|(turn, _, _, _, _)| turn == &tid),
        "todos os eventos são do turno"
    );
    assert!(events
        .iter()
        .all(|(_, _, _, _, auth)| auth.as_deref() == bearer(TOKEN).as_deref()));
    let delta_text: String = events[..split]
        .iter()
        .map(|(_, _, _, data, _)| data["text"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(delta_text, "Olá do conector");
    assert_eq!(
        events[split].3,
        json!({"id": "tc1", "name": "echo", "args": "{\"texto\":\"oi\"}"})
    );
    assert_eq!(
        events[split + 1].3,
        json!({"id": "tc1", "name": "echo", "ok": true, "preview": "oi"})
    );
    let done = &events[split + 2].3;
    assert_eq!(done["turnId"], tid);
    assert_eq!(done["sessionId"], sid);
    assert_eq!(done["text"], "Olá do conector");
    assert_eq!(done["messageId"], message_id);
    assert_eq!(done["userMessageId"], user_message_id);
    for key in [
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
    // The two injected 503s appear as rejected attempts; nothing accepted twice.
    let rejected: Vec<&str> = attempts
        .iter()
        .filter(|(_, ok)| !*ok)
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(
        rejected,
        vec!["delta", "delta"],
        "os dois primeiros envios falharam e foram repetidos: {attempts:?}"
    );
    let accepted: Vec<&str> = attempts
        .iter()
        .filter(|(_, ok)| *ok)
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(accepted, kinds);
    assert_eq!(terminal_marker.as_deref(), Some("done"));
    // The terminal was never retried or sent after itself.
    assert_eq!(attempts.iter().filter(|(k, _)| k == "done").count(), 1);

    // ---- Local diagnostics say the same and never leak the token.
    let (s, conn_view) = env.get("/v1/connector");
    assert_eq!(s, 200, "{conn_view}");
    assert_eq!(conn_view["configured"], true);
    assert_eq!(conn_view["online"], true);
    assert_eq!(conn_view["gateway"], fake.url);
    assert_eq!(conn_view["agentName"], "PC-Conector");
    assert_eq!(conn_view["pendingEvents"], 0);
    assert!(conn_view["eventsSent"].as_u64().unwrap() >= 4);
    assert!(conn_view["reconnects"].as_u64().unwrap() >= 1);
    assert!(conn_view["lastError"].is_null(), "lastError: {conn_view}");
    assert!(conn_view["lastOkAt"].as_i64().unwrap() > 0);
    let view_text = conn_view.to_string();
    assert!(
        !view_text.contains(TOKEN),
        "o token vazou em /v1/connector: {view_text}"
    );
    let bodies = with_state(&fake, |st| {
        st.responds
            .values()
            .map(|r| r.body.clone())
            .collect::<Vec<_>>()
    });
    for body in bodies {
        assert!(
            !body.contains(TOKEN),
            "token vazou num corpo de resposta: {body}"
        );
    }

    // ---- Pairing: local POST /v1/pairing calls the gateway's
    // /v1/pairing-codes with the agent token and builds the deep link.
    let (s, pair) = env.post("/v1/pairing", json!({}));
    assert_eq!(s, 200, "{pair}");
    assert_eq!(pair["code"], "WXYZ-2345");
    assert_eq!(pair["gatewayUrl"], fake.url);
    assert_eq!(pair["expiresIn"], 300);
    assert!(pair["expiresAt"].as_i64().unwrap() > 0);
    let deep_link = pair["deepLink"].as_str().unwrap();
    let encoded = deep_link
        .strip_prefix("zerith://pair?d=")
        .expect("deep link zerith://pair?d=");
    assert!(
        encoded
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "base64url sem padding: {encoded}"
    );
    let payload = String::from_utf8(base64url_decode(encoded)).unwrap();
    assert_eq!(
        payload,
        format!(
            "{{\"v\":1,\"url\":\"{}\",\"code\":\"WXYZ-2345\"}}",
            fake.url
        )
    );
    let pv: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(pv["v"], 1);
    assert_eq!(pv["url"], fake.url);
    assert_eq!(pv["code"], "WXYZ-2345");
    let (last_auth, last_body) = with_state(&fake, |st| {
        (
            st.pairing_request_auths.last().cloned().flatten(),
            st.pairing_requests.last().cloned(),
        )
    });
    assert_eq!(last_auth.as_deref(), bearer(TOKEN).as_deref());
    assert_eq!(last_body, Some(json!({})), "pairing-codes recebe body {{}}");
    let pair_text = pair.to_string();
    assert!(
        !pair_text.contains(TOKEN),
        "o token vazou no pareamento: {pair_text}"
    );

    // Gateway refuses pairing -> local 503 gateway_unavailable, token stays out.
    fake.state().pairing_fail = true;
    let (s, e) = env.post("/v1/pairing", json!({}));
    assert_error(s, &e, 503, "gateway_unavailable");
    assert!(!e.to_string().contains(TOKEN), "token vazou no erro: {e}");
    fake.state().pairing_fail = false;

    // ---- Stop: threads end and the process would exit cleanly.
    conn.stop();
    assert!(!conn.is_running());
    // No state guard is alive here, so the connector threads were able to finish.
    assert!(with_state(&fake, |st| st.polls >= 5));
}

#[test]
fn connector_treats_409_on_events_as_already_terminal_and_never_retries_it() {
    let fake = FakeGateway::start(TOKEN, "");
    let env = gateway_env(&fake, TOKEN);
    {
        let mut st = fake.state();
        st.workspace = env.workspace.to_string_lossy().into_owned();
        st.conflict_on_done = true;
    }
    let mut conn = start_connector(&env.hub, &env.base, fast_options()).expect("iniciar conector");
    wait_until(
        "o fluxo completo com 409 no terminal",
        Duration::from_secs(25),
        || {
            with_state(&fake, |st| {
                st.responds.contains_key("c-delete") && st.terminals.values().any(|k| k == "done")
            })
        },
    );
    wait_until("a outbox esvaziar", Duration::from_secs(10), || {
        env.hub.outbox.as_ref().is_some_and(|o| o.is_empty())
    });
    let (_tid, accepted, attempts, terminal_marker) = with_state(&fake, |st| {
        (
            st.started_turn_id.clone().expect("turno iniciado"),
            st.events.iter().map(|e| e.kind.clone()).collect::<Vec<_>>(),
            st.event_attempts
                .iter()
                .map(|a| a.kind.clone())
                .collect::<Vec<_>>(),
            st.terminals
                .get(st.started_turn_id.as_deref().unwrap_or(""))
                .cloned(),
        )
    });
    // delta/delta/tool_call/tool_result were accepted (consecutive deltas may
    // coalesce into 1 HTTP POST); done got 409 and was treated as finalized
    // (popped, not stored as a new event in the fake).
    assert!(
        !accepted.iter().any(|k| k == "done"),
        "o done não entra no stream quando o gateway responde 409: {accepted:?}"
    );
    assert!(
        (3..=4).contains(&accepted.len()),
        "esperava 1..=2 deltas + tool_call + tool_result: {accepted:?}"
    );
    let split = accepted.len() - 2;
    assert_eq!(
        &accepted[split..],
        ["tool_call", "tool_result"],
        "os dois últimos eventos aceitos devem ser tool_call e tool_result: {accepted:?}"
    );
    assert!(
        accepted[..split].iter().all(|k| k == "delta"),
        "eventos anteriores devem ser delta: {accepted:?}"
    );
    assert_eq!(
        attempts.iter().filter(|k| k.as_str() == "done").count(),
        1,
        "409 não pode ser repetido: {attempts:?}"
    );
    assert_eq!(terminal_marker.as_deref(), Some("done"));
    let info = env.hub.connector.snapshot();
    // The done 409 was a definitive answer from the gateway, not a retry loop:
    // only the accepted events count as delivered.
    assert_eq!(info.events_sent, accepted.len() as u64, "{info:?}");
    assert_eq!(env.hub.outbox.as_ref().map(|o| o.len()), Some(0));
    assert!(info.online);
    // The rest of the flow still worked: the turn is done locally.
    let (status, view) = response_json(&fake, "c-get-turn");
    assert_eq!(status, 200);
    assert_eq!(view["state"], "done");
    assert_eq!(view["report"]["text"], "Olá do conector");
    // The connector kept working after the 409: later commands were answered.
    assert_eq!(
        command_ids(&fake).len(),
        9,
        "o 409 no terminal não pode travar o conector"
    );
    conn.stop();
}

#[test]
fn connector_with_a_bad_token_stays_offline_backs_off_and_never_leaks_the_token() {
    let fake = FakeGateway::start(TOKEN, "");
    let wrong = "token-errado-do-agente-xyz";
    let env = gateway_env(&fake, wrong);
    let mut conn = start_connector(&env.hub, &env.base, fast_options()).expect("iniciar conector");
    // Poll gets 401 each time; the connector marks itself offline and retries
    // with backoff (never a hot loop, never a crash).
    wait_until(
        "pelo menos 3 tentativas com token inválido",
        Duration::from_secs(15),
        || with_state(&fake, |st| st.auth_failures >= 3),
    );
    let info = env.hub.connector.snapshot();
    assert!(info.configured);
    assert!(
        !info.online,
        "token inválido não pode aparecer como online: {info:?}"
    );
    let err = info.last_error.clone().expect("lastError preenchido");
    assert!(
        err.contains("401") || err.to_ascii_lowercase().contains("autorizado"),
        "lastError: {err}"
    );
    assert!(!err.contains(wrong), "o token vazou no lastError: {err}");
    assert!(!info.gateway.as_deref().unwrap_or("").contains(wrong));
    let (auth_failures, polls) = with_state(&fake, |st| (st.auth_failures, st.polls));
    assert!(polls >= 3 && auth_failures >= 3);
    // Local view never contains the token.
    let (s, view) = env.get("/v1/connector");
    assert_eq!(s, 200);
    assert_eq!(view["online"], false);
    assert!(!view.to_string().contains(wrong), "token vazou: {view}");
    assert!(!view["lastError"].as_str().unwrap_or("").contains(wrong));
    // Pairing through a rejected token: 503 gateway_unavailable, readable, no token.
    let (s, e) = env.post("/v1/pairing", json!({}));
    assert_error(s, &e, 503, "gateway_unavailable");
    let text = e.to_string();
    assert!(!text.contains(wrong), "token vazou: {text}");
    assert!(
        text.contains("401") || text.to_ascii_lowercase().contains("autorizado"),
        "{text}"
    );
    // Nothing was accepted as an event or command response.
    let (events_empty, responds_empty, last_pair_auth) = with_state(&fake, |st| {
        (
            st.events.is_empty(),
            st.responds.is_empty(),
            st.pairing_request_auths.last().cloned().flatten(),
        )
    });
    assert!(events_empty && responds_empty);
    assert_eq!(last_pair_auth.as_deref(), bearer(wrong).as_deref());
    conn.stop();
    assert!(!conn.is_running());
}
