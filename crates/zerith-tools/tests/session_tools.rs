//! Read-before-edit, background shell, web_fetch and the argument checks of
//! the tools the runtime settles (tasks, ask_user, skill).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zerith_providers::Cancel;
use zerith_security::{preset, Mode, Policy};
use zerith_tools::{AgentRequest, CallCtx, EventSink, Registry, Services, ToolError};

struct NoServices;

impl Services for NoServices {
    fn agent(
        &self,
        _: &str,
        _: AgentRequest,
        _: &Cancel,
        _: Instant,
        _: EventSink,
    ) -> Result<String, String> {
        Err("sem subagentes".into())
    }
    fn agent_result(&self, _: &str, _: &str, _: &Cancel, _: Instant) -> Result<String, String> {
        Err("sem subagentes".into())
    }
    fn tasks(&self, _: &str, _: &str, _: &Value) -> Result<String, String> {
        Err("sem tarefas".into())
    }
    fn skill(&self, _: &str) -> Result<zerith_tools::SkillLoad, String> {
        Err("sem skills".into())
    }
}

fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap()
}

fn policy(dir: &std::path::Path) -> Policy {
    Policy::new(preset("workspace-write").unwrap(), Mode::Bypass, dir)
}

fn call(r: &Registry, p: &Policy, name: &str, args: Value) -> Result<String, ToolError> {
    let ctx = CallCtx {
        workspace: &p.workspace,
        policy: p,
        memory: None,
        scope: None,
    };
    r.call(name, &args, &ctx)
}

fn bound(session: &str) -> Registry {
    let r = Registry::new();
    r.host().bind(session, Arc::new(NoServices));
    r
}

// --- read-before-edit -------------------------------------------------------

#[test]
fn editing_an_unread_file_is_refused_until_it_is_read() {
    let dir = scratch();
    std::fs::write(dir.path().join("a.txt"), "um dois").unwrap();
    let p = policy(dir.path());
    let r = bound("s-unread");
    let edit = json!({"path": "a.txt", "old_string": "um", "new_string": "1"});

    let e = call(&r, &p, "edit_file", edit.clone())
        .unwrap_err()
        .to_string();
    assert!(e.contains("read_file"), "{e}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "um dois"
    );
    let w = call(
        &r,
        &p,
        "write_file",
        json!({"path": "a.txt", "content": "x"}),
    )
    .unwrap_err()
    .to_string();
    assert!(w.contains("read_file"), "{w}");

    call(&r, &p, "read_file", json!({"path": "a.txt"})).unwrap();
    call(&r, &p, "edit_file", edit).unwrap();
    // The edit refreshed what the session knows: a second edit needs no re-read.
    call(
        &r,
        &p,
        "edit_file",
        json!({"path": "a.txt", "old_string": "dois", "new_string": "2"}),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "1 2"
    );
}

#[test]
fn a_file_changed_after_the_read_must_be_read_again() {
    let dir = scratch();
    let f = dir.path().join("b.txt");
    std::fs::write(&f, "v1").unwrap();
    let p = policy(dir.path());
    let r = bound("s-stale");
    call(&r, &p, "read_file", json!({"path": "b.txt"})).unwrap();

    // Someone else rewrites it; force a distinct mtime on coarse filesystems.
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(&f, "v2 externo").unwrap();
    let t = std::fs::metadata(&f).unwrap().modified().unwrap() + Duration::from_secs(2);
    std::fs::File::options()
        .write(true)
        .open(&f)
        .unwrap()
        .set_modified(t)
        .unwrap();

    let e = call(
        &r,
        &p,
        "edit_file",
        json!({"path": "b.txt", "old_string": "v2", "new_string": "v3"}),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("mudou"), "{e}");
    call(&r, &p, "read_file", json!({"path": "b.txt"})).unwrap();
    call(
        &r,
        &p,
        "edit_file",
        json!({"path": "b.txt", "old_string": "v2", "new_string": "v3"}),
    )
    .unwrap();
}

#[test]
fn new_files_need_no_read_and_sessions_do_not_share_reads() {
    let dir = scratch();
    let p = policy(dir.path());
    let a = bound("s-a");
    call(
        &a,
        &p,
        "write_file",
        json!({"path": "novo.txt", "content": "oi"}),
    )
    .unwrap();
    // `a` wrote it, so it may edit; `b` (another session) has not seen it.
    call(
        &a,
        &p,
        "edit_file",
        json!({"path": "novo.txt", "old_string": "oi", "new_string": "ola"}),
    )
    .unwrap();
    let b = bound("s-b");
    assert!(call(
        &b,
        &p,
        "edit_file",
        json!({"path": "novo.txt", "old_string": "ola", "new_string": "x"}),
    )
    .is_err());
}

#[test]
fn an_unbound_registry_keeps_the_old_permissive_behaviour() {
    let dir = scratch();
    std::fs::write(dir.path().join("c.txt"), "x").unwrap();
    let p = policy(dir.path());
    let r = Registry::new();
    call(
        &r,
        &p,
        "edit_file",
        json!({"path": "c.txt", "old_string": "x", "new_string": "y"}),
    )
    .unwrap();
}

// --- background shell -------------------------------------------------------

fn wait_for(r: &Registry, p: &Policy, id: &str, needle: &str) -> String {
    let mut all = String::new();
    for _ in 0..200 {
        all.push_str(&call(r, p, "shell_output", json!({"id": id})).unwrap());
        if all.contains(needle) {
            return all;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("never saw {needle:?} in {all:?}");
}

fn job_id(s: &str) -> String {
    s.split_whitespace().next().unwrap().to_string()
}

#[test]
fn a_background_job_returns_at_once_and_streams_new_lines_only() {
    let dir = scratch();
    let p = policy(dir.path());
    let r = bound("s-bg");
    let cmd = if cfg!(windows) {
        "echo primeiro&& powershell -NoProfile -Command Start-Sleep 4&& echo segundo"
    } else {
        "echo primeiro; sleep 4; echo segundo"
    };
    // Well under the 4 s the command takes; opening a job alone can pass 1 s
    // on a busy Windows machine.
    let t = Instant::now();
    let started = call(
        &r,
        &p,
        "shell",
        json!({"command": cmd, "run_in_background": true}),
    )
    .unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(3),
        "did not return at once"
    );
    let id = job_id(&started);

    let first = wait_for(&r, &p, &id, "primeiro");
    assert!(first.contains("primeiro"));
    let rest = wait_for(&r, &p, &id, "segundo");
    assert!(!rest.contains("primeiro\nprimeiro"), "{rest}");
    // After the exit the state says so and the old lines are not repeated.
    let mut done = String::new();
    for _ in 0..100 {
        done = call(&r, &p, "shell_output", json!({"id": id})).unwrap();
        if done.contains("terminou") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(done.contains("terminou (exit 0)"), "{done}");
    assert!(
        !done.contains("primeiro") && !done.contains("segundo"),
        "{done}"
    );
}

#[test]
fn a_job_can_be_killed_and_the_table_is_capped_at_four() {
    let dir = scratch();
    let p = policy(dir.path());
    let r = bound("s-cap");
    let long = if cfg!(windows) {
        "ping -n 30 127.0.0.1 >nul"
    } else {
        "sleep 30"
    };
    let mut ids = Vec::new();
    for _ in 0..4 {
        let s = call(
            &r,
            &p,
            "shell",
            json!({"command": long, "run_in_background": true}),
        )
        .unwrap();
        ids.push(job_id(&s));
    }
    let fifth = call(
        &r,
        &p,
        "shell",
        json!({"command": long, "run_in_background": true}),
    )
    .unwrap_err()
    .to_string();
    assert!(fifth.contains("4 jobs"), "{fifth}");

    let k = call(&r, &p, "shell_kill", json!({"id": ids[0]})).unwrap();
    assert!(k.contains("encerrado"), "{k}");
    let after = call(&r, &p, "shell_output", json!({"id": ids[0]})).unwrap();
    assert!(after.contains("terminou"), "{after}");
    // A slot is free again.
    let again = call(
        &r,
        &p,
        "shell",
        json!({"command": long, "run_in_background": true}),
    )
    .unwrap();
    assert!(again.contains("job-"));
    assert!(call(&r, &p, "shell_kill", json!({"id": "job-0"})).is_err());
    // Dropping the registry kills the rest (no leaked ping/sleep for 30 s).
    drop(r);
}

/// A plain background job tells the turn once when it ends (exit and last
/// lines), like a monitor's final notice; `process` reads, lists and kills,
/// and a job killed on purpose says nothing.
#[test]
fn a_finished_background_job_notifies_once_and_process_handles_the_rest() {
    let dir = scratch();
    let p = policy(dir.path());
    let r = bound("s-done");
    let cmd = if cfg!(windows) {
        "echo linha-a&& echo linha-b&& exit 3"
    } else {
        "echo linha-a; echo linha-b; exit 3"
    };
    let started = call(
        &r,
        &p,
        "shell",
        json!({"command": cmd, "run_in_background": true}),
    )
    .unwrap();
    assert!(started.contains("aviso"), "{started}");
    let id = job_id(&started);
    let mut notes = Vec::new();
    for _ in 0..200 {
        notes.extend(r.host().monitor_notices());
        if !notes.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let text = notes.join("\n");
    assert!(
        text.starts_with(&format!("[Job {id}: ")) && text.contains("terminou (exit 3)"),
        "{text}"
    );
    assert!(
        text.contains("linha-a") && text.contains("linha-b"),
        "{text}"
    );
    assert!(r.host().monitor_notices().is_empty(), "only once");
    assert!(!r.host().monitors_have_news());

    let listed = call(&r, &p, "process", json!({"action": "list"})).unwrap();
    assert!(
        listed.contains(&id) && listed.contains("terminou"),
        "{listed}"
    );
    let out = call(&r, &p, "process", json!({"action": "output", "id": id})).unwrap();
    assert!(
        out.contains("[sem saída nova]"),
        "the notice showed it: {out}"
    );

    let long = if cfg!(windows) {
        "ping -n 30 127.0.0.1 >nul"
    } else {
        "sleep 30"
    };
    let s = call(
        &r,
        &p,
        "shell",
        json!({"command": long, "run_in_background": true}),
    )
    .unwrap();
    let killed = job_id(&s);
    let k = call(&r, &p, "process", json!({"action": "kill", "id": killed})).unwrap();
    assert!(k.contains("encerrado"), "{k}");
    assert!(r.host().monitor_notices().is_empty(), "a kill is not news");
    assert!(call(&r, &p, "process", json!({"action": "nada"})).is_err());

    // The old names run, but only `process` is a listed tool.
    let old = call(&r, &p, "shell_output", json!({"id": killed})).unwrap();
    assert!(old.contains("terminou (encerrado)"), "{old}");
    for old in ["shell_output", "shell_kill"] {
        assert!(r
            .get(old)
            .unwrap()
            .source
            .starts_with(zerith_tools::ALIAS_SOURCE));
    }
    assert_eq!(r.get("process").unwrap().source, "built-in");
}

// --- web_fetch --------------------------------------------------------------

fn serve_once(body: &'static str, ctype: &'static str) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/p", l.local_addr().unwrap());
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

#[test]
fn web_fetch_blocks_loopback_unless_private_is_allowed() {
    let dir = scratch();
    let p = policy(dir.path());
    let r = Registry::new();
    let url = serve_once("<p>segredo interno</p>", "text/html");
    let e = call(&r, &p, "web_fetch", json!({"url": url}))
        .unwrap_err()
        .to_string();
    assert!(e.contains("bloqueado") || e.contains("privado"), "{e}");

    let url = serve_once(
        "<html><body><h1>Oi</h1><p>mundo &amp; mais</p></body></html>",
        "text/html",
    );
    let out = call(
        &r,
        &p,
        "web_fetch",
        json!({"url": url, "allow_private": true, "prompt": "ache o título"}),
    )
    .unwrap();
    assert!(out.starts_with("[pedido: ache o título]"), "{out}");
    assert!(out.contains("# Oi\n\nmundo & mais"), "{out}");
}

/// Manual técnico grande com tabelas: markdown, e com `prompt` só índice +
/// trechos, com a página inteira gravada ao lado dos spills da sessão.
#[test]
fn web_fetch_turns_a_big_manual_into_excerpts_and_saves_the_whole_page() {
    let dir = scratch();
    std::env::set_var("ZERITH_HOME", dir.path().join("home"));
    let p = policy(dir.path());
    let r = bound("s-web");
    let manual = include_str!("fixtures/manual.html");
    let url = serve_once(manual, "text/html; charset=utf-8");
    let whole = call(
        &r,
        &p,
        "web_fetch",
        json!({"url": url, "allow_private": true}),
    )
    .unwrap();
    assert!(whole.contains("| `bgp <as>` | Inicia o BGP no AS local | global | `bgp 65000` |"));
    assert!(!whole.contains("Portal do cliente"));

    let url = serve_once(manual, "text/html; charset=utf-8");
    let prompt = "limite de prefixos recebidos do vizinho BGP";
    let out = call(
        &r,
        &p,
        "web_fetch",
        json!({"url": url, "allow_private": true, "prompt": prompt}),
    )
    .unwrap();
    println!("{out}");
    assert!(out.starts_with(&format!("[pedido: {prompt}]")), "{out}");
    assert!(out.contains("route-limit 1000 80") && !out.contains("traffic classifier"));
    let saved = out
        .lines()
        .find_map(|l| l.strip_prefix("[página completa: "))
        .and_then(|l| l.split(" (leia").next())
        .expect("caminho da página");
    assert!(saved.contains("s-web"), "{saved}");
    let disk = std::fs::read_to_string(saved).unwrap();
    assert!(disk.contains("## NTP") && disk.contains("traffic classifier"));
}

#[test]
fn web_fetch_rejects_other_schemes_and_asks_through_the_policy() {
    let dir = scratch();
    let p = Policy::new(
        preset("workspace-write").unwrap(),
        Mode::Default,
        dir.path(),
    );
    let r = Registry::new();
    for url in ["file:///etc/passwd", "ftp://x/y", "javascript:alert(1)"] {
        let e = call(
            &r,
            &policy(dir.path()),
            "web_fetch",
            json!({"url": url, "allow_private": true}),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("http"), "{url}: {e}");
    }
    let ctx = CallCtx {
        workspace: &p.workspace,
        policy: &p,
        memory: None,
        scope: None,
    };
    let (v, action) = r
        .authorize("web_fetch", &json!({"url": "https://example.com"}), &ctx)
        .unwrap();
    assert!(matches!(v, zerith_security::Verdict::Ask(_)), "{v:?}");
    assert!(matches!(action, Some(zerith_security::Action::Network(_))));
}

#[test]
fn web_fetch_caps_the_body_and_stops_on_cancel() {
    let dir = scratch();
    let p = policy(dir.path());
    let r = Registry::new();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/big", l.local_addr().unwrap());
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let chunk = vec![b'a'; 64 * 1024];
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n"
            );
            for _ in 0..40 {
                if s.write_all(&chunk).is_err() {
                    break;
                }
            }
        }
    });
    // run_raw: the registry's own 30k output cap would hide the fetch cap.
    let ctx = CallCtx {
        workspace: &p.workspace,
        policy: &p,
        memory: None,
        scope: None,
    };
    let out = r
        .run_raw(
            "web_fetch",
            &json!({"url": url, "allow_private": true}),
            &ctx,
            &Cancel::default(),
        )
        .unwrap();
    assert!(
        out.ends_with("[página cortada em 1 MB]"),
        "tail: {}",
        &out[out.len().saturating_sub(40)..]
    );
    assert!(out.len() < (1 << 20) + 100);

    // A server that never answers: cancel must return promptly.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/hang", l.local_addr().unwrap());
    let cancel = Cancel::default();
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        c2.cancel();
    });
    let ctx = CallCtx {
        workspace: &p.workspace,
        policy: &p,
        memory: None,
        scope: None,
    };
    let t = Instant::now();
    let e = r
        .run_approved(
            "web_fetch",
            &json!({"url": url, "allow_private": true}),
            &ctx,
            &cancel,
        )
        .unwrap_err();
    assert!(matches!(e, ToolError::Cancelled), "{e}");
    assert!(t.elapsed() < Duration::from_secs(3));
    drop(l);
}

#[test]
fn web_search_exists_without_configuration() {
    // No ZERITH_SEARCH_URL: DuckDuckGo. With it: the endpoint.
    assert!(Registry::new().get("web_search").is_some());
    let mut r = Registry::empty();
    r.register(Box::new(zerith_tools::SearchTool::new(
        "http://127.0.0.1:1/s",
    )));
    assert!(r.get("web_search").is_some());
}

#[test]
fn search_tool_returns_the_endpoint_json() {
    let dir = scratch();
    let p = policy(dir.path());
    let url = serve_once(r#"{"results":[{"title":"x"}]}"#, "application/json");
    let mut r = Registry::empty();
    r.register(Box::new(zerith_tools::SearchTool::new(format!(
        "{url}?q={{query}}"
    ))));
    let out = call(&r, &p, "web_search", json!({"query": "rust lang"})).unwrap();
    assert!(out.contains("\"title\": \"x\""), "{out}");
}

/// Um servidor HTTP falso que responde `status` + `body` uma vez e devolve,
/// pelo canal, a requisição que recebeu (linha, cabeçalhos e corpo).
fn serve_capture(
    status: &'static str,
    body: &'static str,
) -> (String, std::sync::mpsc::Receiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            s.set_read_timeout(Some(Duration::from_millis(300))).ok();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req);
                let Some(head_end) = text.find("\r\n\r\n") else {
                    continue;
                };
                let len = text[..head_end]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if req.len() >= head_end + 4 + len {
                    break;
                }
            }
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tx.send(String::from_utf8_lossy(&req).into_owned());
        }
    });
    (url, rx)
}

#[test]
fn search_providers_send_their_key_and_read_their_answer() {
    use zerith_tools::{SearchProvider, SearchTool};
    let dir = scratch();
    let p = policy(dir.path());
    let run = |provider: SearchProvider| {
        let mut r = Registry::empty();
        r.register(Box::new(SearchTool::with(provider)));
        call(&r, &p, "web_search", json!({"query": "olt huawei"}))
    };

    let (url, req) = serve_capture(
        "200 OK",
        r#"{"web":{"results":[{"title":"<strong>MA5800</strong> guia","url":"https://e.com/a","description":"configurar <strong>OLT</strong>"}]}}"#,
    );
    let out = run(SearchProvider::Brave {
        url: format!("{url}/res"),
        key: "bk".into(),
    })
    .unwrap();
    assert_eq!(out, "1. MA5800 guia\n   https://e.com/a\n   configurar OLT");
    let got = req.recv().unwrap().to_ascii_lowercase();
    assert!(
        got.starts_with("get /res?q=olt%20huawei&count=10 "),
        "{got}"
    );
    assert!(got.contains("x-subscription-token: bk"), "{got}");

    let (url, req) = serve_capture(
        "200 OK",
        r#"{"results":[{"title":"T","url":"https://t.com","content":"c"},{"title":"sem url","url":"","content":""}]}"#,
    );
    let out = run(SearchProvider::Tavily {
        url: url.clone(),
        key: "tk".into(),
    })
    .unwrap();
    assert_eq!(out, "1. T\n   https://t.com\n   c");
    let got = req.recv().unwrap();
    assert!(got.starts_with("POST / "), "{got}");
    assert!(
        got.to_ascii_lowercase()
            .contains("authorization: bearer tk"),
        "{got}"
    );
    assert!(got.contains(r#""query":"olt huawei""#), "{got}");

    let (url, req) = serve_capture(
        "200 OK",
        r#"{"results":[{"title":"S","url":"http://s.lan/x","content":"local"}]}"#,
    );
    let out = run(SearchProvider::Searxng { url }).unwrap();
    assert!(out.starts_with("1. S\n   http://s.lan/x"), "{out}");
    assert!(req
        .recv()
        .unwrap()
        .starts_with("GET /search?q=olt%20huawei&format=json "));

    // A recusa da API chega ao modelo com o motivo.
    let (url, _req) = serve_capture("401 Unauthorized", r#"{"error":"chave inválida"}"#);
    let e = run(SearchProvider::Brave {
        url,
        key: "x".into(),
    })
    .unwrap_err()
    .to_string();
    assert!(
        e.contains("HTTP 401") && e.contains("chave inválida"),
        "{e}"
    );
}

// --- tools the runtime settles ---------------------------------------------

#[test]
fn argument_checks_for_tasks_ask_user_and_skill() {
    assert!(zerith_tools::check_task_args("task_create", &json!({})).is_err());
    assert!(zerith_tools::check_task_args("task_create", &json!({"subject": "a"})).is_ok());
    assert!(
        zerith_tools::check_task_args("task_update", &json!({"id": 1, "status": "feito"})).is_err()
    );
    assert!(
        zerith_tools::check_task_args("task_update", &json!({"id": 1, "status": "completed"}))
            .is_ok()
    );
    assert!(zerith_tools::check_skill_args(&json!({"name": "x"})).is_ok());
    assert!(zerith_tools::check_skill_args(&json!({})).is_err());

    let q = json!({"questions": [{"question": "Qual?", "header": "Escolha muito longa mesmo",
        "options": [{"label": "A"}, {"label": "B", "description": "d"}], "multi_select": true}]});
    let parsed = zerith_tools::parse_questions(&q).unwrap();
    assert_eq!(parsed[0].header.chars().count(), 12);
    assert!(parsed[0].multi_select);
    assert!(zerith_tools::parse_questions(&json!({"questions": []})).is_err());
    assert!(zerith_tools::parse_questions(
        &json!({"questions": [{"question": "q", "options": [{"label": "só uma"}]}]})
    )
    .is_err());

    // Called straight through an unbound registry, they fail with a reason.
    let dir = scratch();
    let p = policy(dir.path());
    let r = Registry::new();
    let e = call(&r, &p, "task_create", json!({"subject": "a"}))
        .unwrap_err()
        .to_string();
    assert!(e.contains("indisponível"), "{e}");
}

#[test]
fn the_new_tools_are_in_the_default_registry() {
    let r = Registry::new();
    for n in [
        "task_create",
        "task_update",
        "task_list",
        "agent",
        "agent_result",
        "skill",
        "skill_search",
        "ask_user",
        "shell_output",
        "shell_kill",
        "process",
        "web_fetch",
    ] {
        assert!(r.get(n).is_some(), "{n}");
    }
    assert!(r.concurrency_safe("agent", &json!({})));
    assert!(!r.concurrency_safe("task_create", &json!({})));
}

/// The shell tool runs inside the jail: a real command still works, and a
/// timeout takes the whole tree down instead of leaving a grandchild behind.
#[test]
#[cfg(windows)]
fn shell_runs_jailed_and_returns_at_the_timeout() {
    use std::time::{Duration, Instant};
    use zerith_providers::Cancel;
    use zerith_security::{Policy, PRESETS};

    let dir = tempfile::Builder::new()
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let policy = Policy::new(&PRESETS[2], zerith_security::Mode::Bypass, dir.path());
    let reg = zerith_tools::Registry::new();
    let ctx = zerith_tools::CallCtx {
        workspace: dir.path(),
        policy: &policy,
        memory: None,
        scope: None,
    };
    let ok = reg
        .run_approved(
            "shell",
            &serde_json::json!({"command": "echo jailed-ok"}),
            &ctx,
            &Cancel::default(),
        )
        .expect("a jailed command still runs");
    assert!(ok.contains("jailed-ok"), "{ok}");

    // Past its timeout the jailed command returns as a job, and the job's
    // kill stops it.
    let start = Instant::now();
    let out = reg
        .run_approved(
            "shell",
            &serde_json::json!({"command": "ping -n 30 127.0.0.1 >nul", "timeout_secs": 1}),
            &ctx,
            &Cancel::default(),
        )
        .expect("past the timeout the command becomes a job");
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "the call did not return at the timeout: {out}"
    );
    assert!(out.contains("continua em segundo plano"), "{out}");
    let id = out.split_whitespace().next().unwrap();
    let killed = reg
        .run_approved(
            "process",
            &serde_json::json!({"action": "kill", "id": id}),
            &ctx,
            &Cancel::default(),
        )
        .expect("the job stops");
    assert!(!killed.is_empty());
}

/// The point of shipping a program with a skill: the model's shell finds it
/// with no install step and without touching the user's own PATH. Uses a tiny
/// stand-in program so the test needs no real tool.
#[test]
#[cfg(windows)]
fn the_shell_finds_a_program_that_ships_with_the_app() {
    use zerith_providers::Cancel;
    use zerith_security::{Mode, Policy, PRESETS};

    let dir = tempfile::Builder::new()
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let tools = dir.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    // A program named `zerith-bundled-probe` in the bundled folder: a batch
    // file for cmd, a script for Git Bash (which does not run `.cmd` by name).
    std::fs::write(
        tools.join("zerith-bundled-probe.cmd"),
        "@echo bundled-ok\r\n",
    )
    .unwrap();
    std::fs::write(
        tools.join("zerith-bundled-probe"),
        "#!/bin/sh\necho bundled-ok\n",
    )
    .unwrap();

    let policy = Policy::new(&PRESETS[2], Mode::Bypass, dir.path());
    let reg = zerith_tools::Registry::new();
    let ctx = zerith_tools::CallCtx {
        workspace: dir.path(),
        policy: &policy,
        memory: None,
        scope: None,
    };
    let run = |cmd: &str| {
        reg.run_approved(
            "shell",
            &serde_json::json!({"command": cmd}),
            &ctx,
            &Cancel::default(),
        )
    };

    // Not on the user's PATH: not found.
    assert!(run("zerith-bundled-probe").is_err());

    // Same call with the bundled folder announced: found.
    std::env::set_var("ZERITH_BUNDLED_TOOLS", &tools);
    let out = run("zerith-bundled-probe").expect("found through the bundled folder");
    std::env::remove_var("ZERITH_BUNDLED_TOOLS");
    assert!(out.contains("bundled-ok"), "{out}");
}
