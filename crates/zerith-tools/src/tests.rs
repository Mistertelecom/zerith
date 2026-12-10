use super::*;
use serde_json::json;
use zerith_security::{preset, Mode};

fn scratch() -> tempfile::TempDir {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
    std::fs::create_dir_all(&p).unwrap();
    tempfile::Builder::new().tempdir_in(p).unwrap()
}

fn policy(dir: &Path, mode: Mode) -> Policy {
    Policy::new(preset("workspace-write").unwrap(), mode, dir)
}

fn ctx(policy: &Policy) -> CallCtx<'_> {
    CallCtx {
        workspace: policy.workspace.as_path(),
        policy,
        memory: None,
        scope: None,
    }
}

#[test]
fn the_catalog_lists_every_tool_with_a_description() {
    let r = Registry::new();
    let cat = r.catalog();
    assert!(cat.contains("read_file: "));
    assert_eq!(cat.lines().count(), r.specs().len());
}

#[test]
fn writing_inside_the_workspace_succeeds_and_reads_back_numbered() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::AcceptEdits);
    let (r, c) = (Registry::new(), ctx(&p));
    r.call(
        "write_file",
        &json!({"path": "a/b.txt", "content": "um\ndois\ntres"}),
        &c,
    )
    .unwrap();
    let out = r
        .call(
            "read_file",
            &json!({"path": "a/b.txt", "offset": 2, "limit": 1}),
            &c,
        )
        .unwrap();
    assert!(out.starts_with("2\tdois\n"), "{out}");
    assert!(out.contains("linhas 2-2 de 3"), "{out}");
}

#[test]
fn a_write_outside_the_workspace_is_not_silently_allowed() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::AcceptEdits);
    let r = Registry::new();
    let args = json!({"path": "../../outside.txt", "content": "x"});
    let (v, _) = r.authorize("write_file", &args, &ctx(&p)).unwrap();
    assert!(matches!(v, Verdict::Ask(_)));
    assert!(matches!(
        r.call("write_file", &args, &ctx(&p)),
        Err(ToolError::Denied(_))
    ));
}

#[test]
fn reads_outside_the_workspace_ask_instead_of_reading_anything() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Default);
    let r = Registry::new();
    let outside = dir.path().parent().unwrap().to_string_lossy().to_string();
    for (tool, args) in [
        ("read_file", json!({"path": format!("{outside}/x")})),
        ("list_dir", json!({"path": outside})),
        ("glob", json!({"pattern": "*", "path": outside})),
        ("grep", json!({"query": "x", "path": outside})),
    ] {
        let (v, _) = r.authorize(tool, &args, &ctx(&p)).unwrap();
        assert!(matches!(v, Verdict::Ask(_)), "{tool}: {v:?}");
    }
}

#[test]
fn edit_requires_a_unique_match_unless_replace_all() {
    let dir = scratch();
    std::fs::write(dir.path().join("f.txt"), "a x a").unwrap();
    let p = policy(dir.path(), Mode::AcceptEdits);
    let (r, c) = (Registry::new(), ctx(&p));
    let dup = r
        .call(
            "edit_file",
            &json!({"path": "f.txt", "old_string": "a", "new_string": "b"}),
            &c,
        )
        .unwrap_err();
    assert!(dup.to_string().contains("2 vezes"), "{dup}");
    let missing = r
        .call(
            "edit_file",
            &json!({"path": "f.txt", "old_string": "zz", "new_string": "b"}),
            &c,
        )
        .unwrap_err();
    assert!(missing.to_string().contains("não encontrado"));
    r.call(
        "edit_file",
        &json!({"path": "f.txt", "old_string": "a", "new_string": "b", "replace_all": true}),
        &c,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("f.txt")).unwrap(),
        "b x b"
    );
}

#[test]
fn edit_tolerates_lost_indentation_and_points_at_the_closest_line() {
    let dir = scratch();
    let f = dir.path().join("m.rs");
    std::fs::write(
        &f,
        "fn main() {
    let total = soma(a, b);
    println!(\"{total}\");
}
",
    )
    .unwrap();
    let p = policy(dir.path(), Mode::AcceptEdits);
    let (r, c) = (Registry::new(), ctx(&p));
    r.call("read_file", &json!({"path": "m.rs"}), &c).unwrap();
    let out = r
        .call(
            "edit_file",
            &json!({"path": "m.rs", "old_string": "let total = soma(a, b);
println!(\"{total}\");", "new_string": "    let total = soma(a, c);
    println!(\"{total}\");"}),
            &c,
        )
        .unwrap();
    assert!(out.contains("ignorando espaços"), "{out}");
    assert!(std::fs::read_to_string(&f).unwrap().contains(
        "    let total = soma(a, c);
    println!"
    ));
    let miss = r
        .call(
            "edit_file",
            &json!({"path": "m.rs", "old_string": "let total = soma(x, y, z);", "new_string": "x"}),
            &c,
        )
        .unwrap_err()
        .to_string();
    assert!(
        miss.contains("linhas mais parecidas") && miss.contains("2	    let total = soma(a, c);"),
        "{miss}"
    );
}

#[test]
fn glob_and_grep_walk_the_tree_and_skip_target() {
    let dir = scratch();
    std::fs::create_dir_all(dir.path().join("src/sub")).unwrap();
    std::fs::create_dir_all(dir.path().join("target")).unwrap();
    std::fs::write(dir.path().join("src/sub/a.rs"), "fn Main() {}").unwrap();
    std::fs::write(dir.path().join("src/b.txt"), "main").unwrap();
    std::fs::write(dir.path().join("target/c.rs"), "fn main() {}").unwrap();
    let p = policy(dir.path(), Mode::Default);
    let (r, c) = (Registry::new(), ctx(&p));
    let g = r.call("glob", &json!({"pattern": "**/*.rs"}), &c).unwrap();
    assert_eq!(g, "src/sub/a.rs");
    let hits = r
        .call("grep", &json!({"query": "main", "glob": "*.rs"}), &c)
        .unwrap();
    assert_eq!(hits, "src/sub/a.rs:1: fn Main() {}");
    std::fs::write(
        dir.path().join("src/d.rs"),
        "fn f() {
    let alvo = 1;
}
",
    )
    .unwrap();
    let indented = r.call("grep", &json!({"query": "alvo"}), &c).unwrap();
    assert!(
        indented.ends_with(":2:     let alvo = 1;"),
        "a indentação é o que o edit_file precisa copiar: {indented}"
    );
}

/// A plan run got "nenhum arquivo encontrado" for `src/**/*.{ts,tsx,css}`
/// and "nenhuma ocorrência" for a grep filtered with `!**/.tmp-probe/**`,
/// over a project where both had answers.
#[test]
fn braces_and_negated_filters_find_what_is_there() {
    let dir = scratch();
    std::fs::create_dir_all(dir.path().join("src/ui")).unwrap();
    std::fs::create_dir_all(dir.path().join(".tmp-probe")).unwrap();
    std::fs::create_dir_all(dir.path().join("server")).unwrap();
    std::fs::write(dir.path().join("src/ui/a.tsx"), "x").unwrap();
    std::fs::write(dir.path().join("src/b.ts"), "x").unwrap();
    std::fs::write(dir.path().join("src/c.css"), "x").unwrap();
    std::fs::write(dir.path().join("src/d.md"), "x").unwrap();
    std::fs::write(
        dir.path().join("server/routes.go"),
        "r.Post(\"/maps/{id}/auto-layout\", h)",
    )
    .unwrap();
    std::fs::write(dir.path().join(".tmp-probe/big.js"), "auto-layout").unwrap();
    // Latin-1 bytes (é = 0xE9) are still searchable text.
    std::fs::write(
        dir.path().join("server/notas.txt"),
        b"posi\xe7\xe3o auto-layout",
    )
    .unwrap();
    let p = policy(dir.path(), Mode::Default);
    let (r, c) = (Registry::new(), ctx(&p));
    let g = r
        .call("glob", &json!({"pattern": "src/**/*.{ts,tsx,css}"}), &c)
        .unwrap();
    assert_eq!(g, "src/b.ts\nsrc/c.css\nsrc/ui/a.tsx", "{g}");
    let g = r
        .call("glob", &json!({"pattern": "*.{md,go}"}), &c)
        .unwrap();
    assert_eq!(g, "server/routes.go\nsrc/d.md", "{g}");
    let hits = r
        .call(
            "grep",
            &json!({"query": "auto-layout|autoLayout", "output_mode": "files",
                    "glob": "!**/.tmp-probe/**"}),
            &c,
        )
        .unwrap();
    assert!(hits.contains("server/routes.go"), "{hits}");
    assert!(hits.contains("server/notas.txt"), "{hits}");
    assert!(!hits.contains(".tmp-probe"), "{hits}");
    assert!(crate::builtin::file_glob(
        "**/{node_modules,.tmp-probe}/**",
        "a/.tmp-probe/x.js"
    ));
}

#[test]
fn list_dir_sorts_and_marks_directories() {
    let dir = scratch();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("b.txt"), "x").unwrap();
    let p = policy(dir.path(), Mode::Default);
    let out = Registry::new()
        .call("list_dir", &json!({"path": "."}), &ctx(&p))
        .unwrap();
    assert_eq!(out, "b.txt\nsub/");
}

#[test]
fn list_dir_of_an_empty_folder_names_the_folder() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Default);
    let out = Registry::new()
        .call("list_dir", &json!({"path": "."}), &ctx(&p))
        .unwrap();
    let leaf = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(
        out.starts_with("(pasta vazia: ") && out.ends_with(&format!("{leaf})")),
        "uma pasta vazia diz qual pasta é, não volta vazio: {out}"
    );
}

#[test]
fn shell_runs_captures_output_and_reports_failure() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let (r, c) = (Registry::new(), ctx(&p));
    let ok = r
        .call("shell", &json!({"command": "echo zerith"}), &c)
        .unwrap();
    assert!(ok.starts_with("exit 0") && ok.contains("zerith"), "{ok}");
    let bad = r
        .call("shell", &json!({"command": "exit 3"}), &c)
        .unwrap_err();
    assert!(bad.to_string().starts_with("exit 3"), "{bad}");
}

/// The job id a timed-out `shell` result names (`job-7 continua em ...`).
fn adopted_id(out: &str) -> String {
    assert!(out.contains("continua em segundo plano"), "{out}");
    out.split_whitespace().next().unwrap().to_string()
}

#[test]
fn shell_returns_at_its_timeout_and_the_command_keeps_running_as_a_job() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    // Prints, outlives the timeout, prints again and ends on its own.
    let cmd = if cfg!(windows) {
        "echo first && ping -n 4 127.0.0.1 > hold.txt && echo second"
    } else {
        "echo first && sleep 3 && echo second"
    };
    let r = Registry::new();
    let started = Instant::now();
    let out = r
        .call(
            "shell",
            &json!({"command": cmd, "timeout_secs": 1}),
            &ctx(&p),
        )
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(3), "returned late");
    let id = adopted_id(&out);
    assert!(out.contains("first"), "{out}");
    let mut seen = String::new();
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until && !seen.contains("exit") {
        std::thread::sleep(Duration::from_millis(300));
        seen.push_str(
            &r.call("process", &json!({"action": "output", "id": id}), &ctx(&p))
                .unwrap(),
        );
    }
    // The rest arrives through the job, once: nothing shown is shown again.
    assert!(seen.contains("second") && seen.contains("exit 0"), "{seen}");
    assert!(!seen.contains("first"), "{seen}");
}

/// A GUI test that outlives its timeout is stuck on its window: it is
/// stopped, not kept.
#[test]
fn a_gui_test_past_its_timeout_is_still_stopped() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let cmd = if cfg!(windows) {
        "ping -n 30 127.0.0.1 > test_app.log && python -m unittest tests.test_app"
    } else {
        "sleep 30 && python -m unittest tests.test_app"
    };
    let started = Instant::now();
    let err = Registry::new()
        .call(
            "shell",
            &json!({"command": cmd, "timeout_secs": 1}),
            &ctx(&p),
        )
        .unwrap_err();
    assert!(err.to_string().contains("tempo esgotado"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn shell_stops_when_the_turn_is_cancelled() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let cancel = Cancel::default();
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        c2.cancel();
    });
    let sleep = if cfg!(windows) {
        "ping -n 30 127.0.0.1 > NUL"
    } else {
        "sleep 30"
    };
    let err = Registry::new()
        .run_approved("shell", &json!({"command": sleep}), &ctx(&p), &cancel)
        .unwrap_err();
    assert!(matches!(err, ToolError::Cancelled), "{err}");
}

#[test]
fn plan_mode_denies_shell_and_writes() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Plan);
    let r = Registry::new();
    let (v, _) = r
        .authorize("shell", &json!({"command": "rm -rf alvo"}), &ctx(&p))
        .unwrap();
    assert!(matches!(v, Verdict::Deny(_)));
}

#[test]
fn big_outputs_are_truncated_with_a_note() {
    let s = truncate(format!("{}error: falhou", "x".repeat(50)), 30);
    assert!(s.starts_with("xxxxxxxxxxxxxxxxxxxx\n"));
    assert!(s.contains("30 de 63"));
    assert!(
        s.ends_with("\n\nor: falhou"),
        "o fim, onde ficam os erros, precisa sobrar: {s}"
    );
}

#[test]
fn an_unknown_tool_names_itself_in_the_error() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Default);
    let err = Registry::new()
        .call("nope", &json!({}), &ctx(&p))
        .unwrap_err();
    assert!(err.to_string().contains("nope"));
}

#[test]
fn an_unknown_tool_lists_the_offered_ones_and_suggests_the_closest() {
    use crate::unknown_tool_message;
    let offered = ["shell", "read_file", "grep", "process", "edit_file"];
    let m = unknown_tool_message("read_fil", &offered);
    assert_eq!(
        m,
        "ferramenta `read_fil` não existe; você quis dizer `read_file`?; disponíveis: edit_file, grep, process, read_file, shell"
    );
    // Claude Code spellings and case slips.
    assert!(unknown_tool_message("Bash", &offered).contains("quis dizer `shell`"));
    assert!(unknown_tool_message("GREP", &offered).contains("quis dizer `grep`"));
    // Nothing close: the list only.
    let far = unknown_tool_message("deploy_kubernetes", &offered);
    assert!(!far.contains("quis dizer"), "{far}");
    assert!(far.ends_with("disponíveis: edit_file, grep, process, read_file, shell"));
    // An empty name gets no catalogue.
    let empty = unknown_tool_message("  ", &offered);
    assert!(empty.contains("vazio") && !empty.contains("disponíveis"));
}

#[test]
fn only_read_only_tools_are_concurrency_safe() {
    let r = Registry::new();
    for name in [
        "read_file",
        "view_image",
        "list_dir",
        "glob",
        "grep",
        "memory_recall",
        "skill",
        "diagnostics",
        "lsp",
    ] {
        assert!(r.concurrency_safe(name, &json!({})), "{name}");
    }
    assert!(r.concurrency_safe("memory", &json!({"action": "recall"})));
    assert!(r.concurrency_safe("process", &json!({"action": "list"})));
    assert!(r.concurrency_safe("process", &json!({"action": "output"})));
    for name in ["write_file", "edit_file", "shell", "nope", "memory_save"] {
        assert!(!r.concurrency_safe(name, &json!({})), "{name}");
    }
    assert!(!r.concurrency_safe("memory", &json!({"action": "save"})));
    assert!(!r.concurrency_safe("process", &json!({"action": "kill"})));
    assert!(r.concurrency_safe("net_snmp", &json!({})));
    assert!(r.concurrency_safe("net_api", &json!({})));
    assert!(r.concurrency_safe("net_api", &json!({"method": "HEAD"})));
    assert!(!r.concurrency_safe("net_api", &json!({"method": "POST"})));
    assert!(r.concurrency_safe("net_zabbix", &json!({"action": "problems"})));
    assert!(!r.concurrency_safe("net_zabbix", &json!({"action": "ack"})));
    assert!(r.concurrency_safe("desktop_inspect", &json!({"action": "windows"})));
    assert!(r.concurrency_safe("desktop_inspect", &json!({"action": "read"})));
    assert!(!r.concurrency_safe("desktop_inspect", &json!({"action": "launch"})));
    assert!(!r.concurrency_safe("desktop_inspect", &json!({"action": "screenshot"})));
    assert!(!r.concurrency_safe("desktop_inspect", &json!({"action": "close"})));
    assert!(!r.concurrency_safe("desktop_inspect", &json!({})));
    assert!(r.uses_memory("memory_recall") && r.uses_memory("memory") && !r.uses_memory("grep"));
}

#[test]
fn grep_modes_case_and_head_limit() {
    let dir = scratch();
    std::fs::write(dir.path().join("a.txt"), "Foo\nfoo\nbar\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "FOO\n").unwrap();
    let p = policy(dir.path(), Mode::Default);
    let (r, c) = (Registry::new(), ctx(&p));
    let g = |args: serde_json::Value| r.call("grep", &args, &c).unwrap();

    assert_eq!(
        g(json!({"query": "foo", "output_mode": "files"})),
        "a.txt\nb.txt"
    );
    assert_eq!(
        g(json!({"query": "foo", "output_mode": "count"})),
        "a.txt:2\nb.txt:1"
    );
    // `-i: false` is case-sensitive.
    assert_eq!(
        g(json!({"query": "foo", "-i": false, "output_mode": "count"})),
        "a.txt:1"
    );
    let limited = g(json!({"query": "foo", "head_limit": 2}));
    assert_eq!(limited.lines().count(), 3, "{limited}");
    assert!(limited.contains("[parado em 2 resultados]"));
    assert!(r
        .call("grep", &json!({"query": "x", "output_mode": "xml"}), &c)
        .is_err());
}

/// A grandchild of the shell lives and dies with it. The grandchild appends
/// to a file: past the timeout it keeps growing (the command became a job),
/// and once the job is killed it stops.
#[test]
fn a_timed_out_command_keeps_its_tree_until_the_job_is_killed() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let cmd = if cfg!(windows) {
        // cmd starts ping as a child: ping is the grandchild of the shell tool.
        "ping -n 40 127.0.0.1 > grand.txt"
    } else {
        "sh -c 'while :; do echo x >> grand.txt; sleep 1; done'"
    };
    let r = Registry::new();
    let out = r
        .call(
            "shell",
            &json!({"command": cmd, "timeout_secs": 2}),
            &ctx(&p),
        )
        .unwrap();
    let id = adopted_id(&out);
    let size = || std::fs::metadata(dir.path().join("grand.txt")).map(|m| m.len());
    let before = size().unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    assert!(size().unwrap() > before, "the job stopped at the timeout");
    r.call("process", &json!({"action": "kill", "id": id}), &ctx(&p))
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let first = size().unwrap();
    assert!(first > 0, "the grandchild never ran");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(size().unwrap(), first, "grandchild survived the kill");
}

#[test]
fn memory_save_writes_once_and_respects_the_pause() {
    use zerith_memory::{MemoryBackend, Scope, SqliteMemory};
    let dir = scratch();
    let p = policy(dir.path(), Mode::Default);
    let mem = SqliteMemory::open(dir.path().join("m.db")).unwrap();
    let scope = Scope::user("t");
    let c = CallCtx {
        memory: Some(&mem),
        scope: Some(&scope),
        ..ctx(&p)
    };
    let r = Registry::new();
    let args = json!({"text": "O usuário prefere o editor Helix", "kind": "preference"});
    // No approval needed, in the strictest asking mode.
    let out = r.call("memory_save", &args, &c).unwrap();
    assert!(out.starts_with("salvo"), "{out}");
    let again = r.call("memory_save", &args, &c).unwrap();
    assert!(again.starts_with("já estava"), "{again}");
    let facts = mem.list(&scope, 10).unwrap();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].kind, zerith_memory::FactKind::Preference);
    assert!(r.uses_memory("memory_save"));

    let bad = r.call("memory_save", &json!({"text": "x", "kind": "segredo"}), &c);
    assert!(bad.is_err());
    mem.set_paused(true).unwrap();
    let paused = r.call("memory_save", &json!({"text": "outro fato"}), &c);
    assert!(matches!(paused, Err(ToolError::Denied(_))), "{paused:?}");
    assert_eq!(mem.list(&scope, 10).unwrap().len(), 1);
}

/// A fact on a subject already in memory is not saved beside it blind: the
/// tool shows the related ones and the model says which one the new fact
/// replaces (or 0). A limitation of Zerith itself is refused.
#[test]
fn saving_a_fact_on_a_known_subject_asks_what_it_replaces() {
    use zerith_memory::{MemoryBackend, Scope, SqliteMemory};
    let dir = scratch();
    let p = policy(dir.path(), Mode::Default);
    let mem = SqliteMemory::open(dir.path().join("m.db")).unwrap();
    let scope = Scope::user("t");
    let c = CallCtx {
        memory: Some(&mem),
        scope: Some(&scope),
        ..ctx(&p)
    };
    let r = Registry::new();
    let save = |args: serde_json::Value| r.call("memory", &args, &c);
    let first = save(json!({"action": "save", "kind": "project",
        "text": "O projeto Orion fica em F:\\PROJETOS TESTE\\SAMPLE-APP"}))
    .unwrap();
    assert!(first.starts_with("salvo"), "{first}");
    let old: i64 = mem.list(&scope, 10).unwrap()[0].id;

    let moved = json!({"action": "save", "kind": "project",
        "text": "O projeto Orion agora fica em D:\\PROJETOS TESTE\\SAMPLE-APP"});
    let asked = save(moved.clone()).unwrap();
    assert!(asked.starts_with("não salvo ainda"), "{asked}");
    assert!(asked.contains(&format!("[#{old}]")), "{asked}");
    assert_eq!(mem.list(&scope, 10).unwrap().len(), 1, "nothing saved yet");

    let mut with = moved.clone();
    with["replaces"] = json!(old);
    let done = save(with).unwrap();
    assert!(done.contains(&format!("substitui o [#{old}]")), "{done}");
    let live = mem.list(&scope, 10).unwrap();
    assert_eq!(live.len(), 1, "the old one left: {live:?}");
    assert!(live[0].text.contains("D:\\"));

    // Another subject that shares words: replaces=0 keeps both.
    let other = save(json!({"action": "save", "kind": "fact", "replaces": 0,
        "text": "O backup do projeto Orion fica em D:\\PROJETOS TESTE\\SAMPLE-APP\\backup"}))
    .unwrap();
    assert!(other.starts_with("salvo"), "{other}");
    assert_eq!(mem.list(&scope, 10).unwrap().len(), 2);

    let bug = save(json!({"action": "save", "kind": "fact",
        "text": "write_file recusa sobrescrever arquivo lido parcial"}));
    assert!(matches!(bug, Err(ToolError::BadArguments(_))), "{bug:?}");
}

/// What the model saves is inferred, and it cannot rewrite or delete a fact
/// the person confirmed, nor one in another scope.
#[test]
fn the_model_cannot_touch_confirmed_or_foreign_facts() {
    use zerith_memory::{Confidence, FactKind, MemoryBackend, Scope, SqliteMemory};
    let dir = scratch();
    let p = policy(dir.path(), Mode::Default);
    let mem = SqliteMemory::open(dir.path().join("m.db")).unwrap();
    let scope = Scope::user("t");
    let c = CallCtx {
        memory: Some(&mem),
        scope: Some(&scope),
        ..ctx(&p)
    };
    let r = Registry::new();
    r.call(
        "memory",
        &json!({"action": "save", "kind": "instruction", "text": "sempre use bash"}),
        &c,
    )
    .unwrap();
    let saved = mem.list(&scope, 10).unwrap();
    assert_eq!(saved[0].confidence, Confidence::Inferred);
    // Its own inferred fact: the model may edit it.
    let own = saved[0].id;
    assert!(r
        .call(
            "memory",
            &json!({"action": "update", "id": own, "text": "use zsh"}),
            &c
        )
        .is_ok());
    // The person's confirmed rule, and another project's fact: refused.
    let mine = mem
        .remember(
            &scope,
            FactKind::Instruction,
            "responda em português",
            Confidence::Confirmed,
            None,
        )
        .unwrap();
    let other = Scope::project("outro");
    let foreign = mem
        .remember(
            &other,
            FactKind::Fact,
            "fato de outro projeto",
            Confidence::Inferred,
            None,
        )
        .unwrap();
    for id in [mine, foreign] {
        let r1 = r.call("memory", &json!({"action": "forget", "id": id}), &c);
        assert!(matches!(r1, Err(ToolError::Denied(_))), "{id}: {r1:?}");
    }
    assert_eq!(mem.get(mine).unwrap().text, "responda em português");

    // A project conversation reads its project plus the user: an inferred
    // user fact (a device saved from another folder) is its to update.
    let ws = dir.path().join("proj");
    std::fs::create_dir_all(&ws).unwrap();
    let project = Scope::workspace(&ws);
    let device = mem
        .remember(
            &scope_user_local(&project),
            FactKind::Entity,
            "Cisco CORE-01 em 10.0.0.1",
            Confidence::Inferred,
            None,
        )
        .unwrap();
    let cp = CallCtx {
        memory: Some(&mem),
        scope: Some(&project),
        ..ctx(&p)
    };
    let upd = r.call(
        "memory",
        &json!({"action": "update", "id": device, "text": "Cisco CORE-01 em 10.0.0.1, SSH 22022"}),
        &cp,
    );
    assert!(upd.is_ok(), "{upd:?}");
    // Another project's fact is still out of reach from here.
    let r2 = r.call("memory", &json!({"action": "forget", "id": foreign}), &cp);
    assert!(matches!(r2, Err(ToolError::Denied(_))), "{r2:?}");
}

/// The user part of a composite project scope (where entities are written).
fn scope_user_local(s: &zerith_memory::Scope) -> zerith_memory::Scope {
    zerith_memory::Scope::user(
        s.as_str()
            .rsplit(zerith_memory::SEP)
            .next()
            .unwrap()
            .trim_start_matches("user:"),
    )
}

/// `memory` com `action` e os nomes antigos levam ao mesmo lugar.
#[test]
fn memory_actions_answer_by_the_new_and_the_old_names() {
    use zerith_memory::{MemoryBackend, Scope, SqliteMemory};
    let dir = scratch();
    let p = policy(dir.path(), Mode::Default);
    let mem = SqliteMemory::open(dir.path().join("m.db")).unwrap();
    let scope = Scope::user("t");
    let c = CallCtx {
        memory: Some(&mem),
        scope: Some(&scope),
        ..ctx(&p)
    };
    let r = Registry::new();
    let out = r
        .call(
            "memory",
            &json!({"action": "save", "text": "O usuário usa Helix"}),
            &c,
        )
        .unwrap();
    assert!(out.starts_with("salvo"), "{out}");
    let id = mem.list(&scope, 10).unwrap()[0].id;
    let found = r
        .call("memory", &json!({"action": "recall", "query": "Helix"}), &c)
        .unwrap();
    assert!(found.contains("Helix"), "{found}");
    assert_eq!(
        r.call("memory_recall", &json!({"query": "Helix"}), &c)
            .unwrap(),
        found
    );
    r.call(
        "memory_update",
        &json!({"id": id, "text": "O usuário usa Neovim"}),
        &c,
    )
    .unwrap();
    let after = r
        .call("memory", &json!({"action": "recall", "query": "*"}), &c)
        .unwrap();
    assert!(after.contains("Neovim"), "{after}");
    r.call("memory", &json!({"action": "forget", "id": id}), &c)
        .unwrap();
    assert!(r.call("memory", &json!({"action": "voa"}), &c).is_err());
    // O nome antigo traz a ação dele e não deixa o modelo trocá-la.
    let forced = r.call("memory_recall", &json!({"action": "forget", "id": id}), &c);
    assert!(forced.is_ok_and(|o| !o.contains("removido")));
}

/// O anúncio só tem os nomes novos; os antigos seguem despachando.
#[test]
fn old_tool_names_dispatch_but_are_not_announced() {
    let r = Registry::new();
    let names: Vec<&str> = r.specs().iter().map(|s| s.name.as_str()).collect();
    for (old, new, _) in zerith_core::tool_alias::LEGACY {
        assert!(!names.contains(old), "{old} ainda anunciado");
        assert!(names.contains(new), "{new} faltando");
        assert_eq!(r.get(old).map(|s| s.name.as_str()), Some(*new), "{old}");
    }
}

/// `cmd` never understood the `\"` that Rust wrote through `.arg`: every path
/// with a space and every `-m "..."` broke.
/// Same check for Git Bash, the default shell when it is installed.
#[cfg(windows)]
#[test]
fn quotes_reach_the_shell_verbatim() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    std::fs::write(dir.path().join("a b.txt"), "conteudo").unwrap();
    let show = if zerith_core::shellparse::windows_bash().is_some() {
        "cat"
    } else {
        "type"
    };
    let ok = Registry::new()
        .call(
            "shell",
            &json!({"command": format!("{show} \"a b.txt\"")}),
            &ctx(&p),
        )
        .expect("a quoted path with a space");
    assert!(ok.contains("conteudo"), "{ok}");
    let echo = Registry::new()
        .call("shell", &json!({"command": "echo \"a b\""}), &ctx(&p))
        .expect("echo with quotes");
    assert!(echo.contains("a b"), "{echo}");
}

/// A file written with CRLF is edited with strings the model saw through
/// `.lines()`, i.e. with LF.
#[test]
fn a_crlf_file_takes_a_multi_line_edit() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let path = dir.path().join("crlf.rs");
    std::fs::write(&path, "um\r\ndois\r\ntres\r\n").unwrap();
    Registry::new()
        .call(
            "edit_file",
            &json!({"path": "crlf.rs", "old_string": "um\ndois", "new_string": "um\nDOIS\nmeio"}),
            &ctx(&p),
        )
        .expect("multi-line edit of a CRLF file");
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(after, "um\r\nDOIS\r\nmeio\r\ntres\r\n", "{after:?}");
}

/// A legacy Latin-1 file reads and edits with the same decoding: an accented
/// `old_string` copied from read_file is found by edit_file, and the bytes
/// on disk stay Latin-1.
#[test]
fn a_latin1_file_reads_and_edits_with_the_same_accents() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    std::fs::write(dir.path().join("velho.txt"), b"N\xfamero 1\n").unwrap();
    let r = Registry::new();
    let text = r
        .call("read_file", &json!({"path": "velho.txt"}), &ctx(&p))
        .expect("a Latin-1 file is readable");
    assert!(text.contains("Número 1"), "{text}");
    r.call(
        "edit_file",
        &json!({"path": "velho.txt", "old_string": "Número 1", "new_string": "Número 2"}),
        &ctx(&p),
    )
    .expect("the accent read is the accent edited");
    assert_eq!(
        std::fs::read(dir.path().join("velho.txt")).unwrap(),
        b"N\xfamero 2\n"
    );
}

/// `ping`/`dir` write the OEM code page: read as UTF-8, `Número` came out
/// as `N\uFFFDmero`.
#[test]
fn console_output_is_read_in_the_machine_code_page() {
    let text = if cfg!(windows) {
        // CP850: 'N' 'u' 'm' 'e' 'r' 'o'  with 'u' = 0x97 in CP850.
        super::builtin::decode(b"N\x97mero")
    } else {
        "Número".to_string()
    };
    assert!(text.contains("mero"), "{text}");
    assert_eq!(super::builtin::decode(b"plain ascii"), "plain ascii");
}

/// A command that leaves a program behind (`start /b`, a dev server) used to
/// keep the output pipes open forever: `out.join()` waited for a process that
/// is not the command. It must return, and say where that program belongs.
/// Written for the shell that runs it: `&` in Git Bash, `start /b` in cmd.
#[cfg(windows)]
#[test]
fn a_grandchild_holding_the_pipe_does_not_hang_the_shell() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let cmd = if zerith_core::shellparse::windows_bash().is_some() {
        "ping -n 12 127.0.0.1 > /dev/null &"
    } else {
        "start /b ping -n 12 127.0.0.1 > NUL"
    };
    let started = Instant::now();
    let out = Registry::new()
        .call(
            "shell",
            &json!({"command": cmd, "timeout_secs": 20}),
            &ctx(&p),
        )
        .expect("the shell itself finished at once");
    let took = started.elapsed();
    assert!(took < Duration::from_secs(8), "took {took:?}");
    assert!(out.contains("exit 0"), "{out}");
}

/// Rewind snapshots the workspace before a shell command that may change it,
/// in the foreground or the background, and never before a read-only one.
#[test]
fn the_shell_hook_fires_only_for_commands_that_may_mutate() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let (r, c) = (Registry::new(), ctx(&p));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    r.host()
        .on_before_shell(move |ws| log.lock().unwrap().push(ws.to_path_buf()));
    r.call("shell", &json!({"command": "echo oi"}), &c).unwrap();
    assert!(seen.lock().unwrap().is_empty(), "read-only: no snapshot");
    r.call("shell", &json!({"command": "echo x > f.txt"}), &c)
        .unwrap();
    r.call(
        "shell",
        &json!({"command": "echo y > g.txt", "run_in_background": true}),
        &c,
    )
    .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![dir.path().to_path_buf(); 2]);
}

/// A command that works outside the workspace (or a chat whose workspace is
/// the home folder) has its snapshot taken of the project it changes.
#[test]
fn the_snapshot_covers_the_project_the_command_works_in() {
    use crate::host::snapshot_root;
    let ws = scratch();
    let other = scratch();
    let app = other.path().join("apps").join("desktop");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::create_dir_all(other.path().join(".git")).unwrap();

    // Inside the workspace: the workspace, as always.
    let inner = ws.path().join("src");
    std::fs::create_dir_all(&inner).unwrap();
    assert_eq!(
        snapshot_root("sed -i s/a/b/ x.ts", &inner, ws.path()),
        ws.path()
    );
    // `cd` into another project: that project's root (it has `.git`).
    let cmd = format!("cd \"{}\" && sed -i s/a/b/ src/x.ts", app.display());
    assert_eq!(snapshot_root(&cmd, ws.path(), ws.path()), other.path());
    // The same through `workdir`.
    assert_eq!(snapshot_root("cat >> x.ts", &app, ws.path()), other.path());
    // A `cd` to a folder that does not exist changes nothing.
    assert_eq!(
        snapshot_root("cd /nao/existe && rm x", ws.path(), ws.path()),
        ws.path()
    );
}

#[cfg(windows)]
#[test]
fn a_git_bash_cd_is_read_as_a_windows_path() {
    let p = crate::host::snapshot_root(
        "cd \"/c/Windows/System32\" && echo x > y",
        Path::new("C:\\nada"),
        Path::new("C:\\nada"),
    );
    // C:\Windows\System32 has no .git: the second level under the drive.
    assert_eq!(p, PathBuf::from("C:\\Windows\\System32"));
}

#[test]
fn at_file_mentions_attach_workspace_files_only() {
    let dir = scratch();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/a.rs"), "fn a() {}").unwrap();
    let out = super::expand_file_mentions("veja @src/a.rs, e @nada.rs e @srv:doc", dir.path());
    assert!(
        out.contains("<arquivo caminho=\"src/a.rs\">\nfn a() {}\n</arquivo>"),
        "{out}"
    );
    assert!(!out.contains("nada.rs\">"), "{out}");
    assert!(!out.contains("srv:doc\">"), "{out}");
    let outside = super::expand_file_mentions("@../fora.txt", &dir.path().join("src"));
    assert_eq!(outside, "@../fora.txt");
}

#[test]
fn array_arguments_sent_as_json_text_are_decoded() {
    let r = Registry::new();
    let mut args = json!({
        "path": "a.txt",
        "edits": "[{\"old_string\": \"a\", \"new_string\": \"b\"}]"
    });
    r.coerce_args("multi_edit", &mut args);
    assert_eq!(args["edits"][0]["new_string"], "b");
    // a string field stays a string, even if it looks like JSON
    let mut w = json!({"path": "x.json", "content": "[1, 2]"});
    r.coerce_args("write_file", &mut w);
    assert_eq!(w["content"], "[1, 2]");
    // text that is not JSON is left for the tool to refuse
    let mut bad = json!({"path": "a.txt", "edits": "[{nope"});
    r.coerce_args("multi_edit", &mut bad);
    assert_eq!(bad["edits"], "[{nope");
}

/// A vault value a tool used (browser `fill_secret`) is scrubbed from every
/// later output of the same host: a page echoing the password back, a `shell`
/// that prints it. Short values are not tracked (too many false hits).
#[test]
fn a_used_vault_value_never_comes_back_in_any_output() {
    let dir = tempfile::tempdir().unwrap();
    let reg = Registry::new();
    reg.host().note_secret("S3nh@Olt!");
    reg.host().note_secret("abc");
    let policy = Policy::new(
        zerith_security::preset("workspace-write").unwrap(),
        zerith_security::Mode::Bypass,
        dir.path(),
    );
    std::fs::write(
        dir.path().join("eco.txt"),
        "login ok, senha S3nh@Olt! aceita; abc",
    )
    .unwrap();
    let ctx = CallCtx {
        workspace: dir.path(),
        policy: &policy,
        memory: None,
        scope: None,
    };
    let out = reg
        .run_raw(
            "read_file",
            &serde_json::json!({"path": "eco.txt"}),
            &ctx,
            &Cancel::default(),
        )
        .unwrap();
    assert!(!out.contains("S3nh@Olt!"), "{out}");
    assert!(out.contains("[redacted]") && out.contains("abc"), "{out}");
}

/// A PDF is read as text, page by page; offset/limit count pages.
#[test]
fn read_file_reads_a_pdf_page_by_page() {
    let dir = scratch();
    let pdf =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/manual.pdf");
    std::fs::copy(&pdf, dir.path().join("manual.pdf")).unwrap();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    let all = reg
        .call(
            "read_file",
            &serde_json::json!({"path": "manual.pdf"}),
            &ctx(&p),
        )
        .unwrap();
    assert!(all.contains("(3 páginas)"), "{all}");
    assert!(
        all.contains("--- página 2 ---") && all.contains("VLAN 100"),
        "{all}"
    );
    let one = reg
        .call(
            "read_file",
            &serde_json::json!({"path": "manual.pdf", "offset": 3, "limit": 1}),
            &ctx(&p),
        )
        .unwrap();
    assert!(one.contains("tres") && !one.contains("VLAN 100"), "{one}");
    let past = reg.call(
        "read_file",
        &serde_json::json!({"path": "manual.pdf", "offset": 9}),
        &ctx(&p),
    );
    assert!(past.is_err());
}

/// A bound session with no services: enough for read-before-edit.
struct NoServices;
impl crate::host::Services for NoServices {
    fn agent(
        &self,
        _: &str,
        _: crate::host::AgentRequest,
        _: &Cancel,
        _: std::time::Instant,
        _: crate::host::EventSink,
    ) -> std::result::Result<String, String> {
        Err("sem agentes".into())
    }
    fn agent_result(
        &self,
        _: &str,
        _: &str,
        _: &Cancel,
        _: std::time::Instant,
    ) -> std::result::Result<String, String> {
        Err("sem agentes".into())
    }
    fn tasks(
        &self,
        _: &str,
        _: &str,
        _: &serde_json::Value,
    ) -> std::result::Result<String, String> {
        Err("sem tarefas".into())
    }
    fn skill(&self, _: &str) -> std::result::Result<crate::host::SkillLoad, String> {
        Err("sem skills".into())
    }
}

#[test]
fn an_edit_result_carries_the_diff_and_stops_after_three_misses() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    reg.host()
        .bind("s-edit-diff", std::sync::Arc::new(NoServices));
    std::fs::write(dir.path().join("a.py"), "a = 1\nb = 2\n").unwrap();
    reg.call("read_file", &json!({"path": "a.py"}), &ctx(&p))
        .unwrap();
    let out = reg
        .call(
            "edit_file",
            &json!({"path": "a.py", "old_string": "a = 1\n", "new_string": "a = 10\n"}),
            &ctx(&p),
        )
        .unwrap();
    assert!(out.contains("[diff]"), "{out}");
    assert!(out.contains("-a = 1") && out.contains("+a = 10"), "{out}");

    // Re-sending the edit that already landed is a no-op, not a miss.
    let again = reg
        .call(
            "edit_file",
            &json!({"path": "a.py", "old_string": "a = 1\n", "new_string": "a = 10\n"}),
            &ctx(&p),
        )
        .unwrap();
    assert!(again.contains("já aplicado"), "{again}");

    // A genuinely wrong old_string escalates after the third miss.
    for n in 1..=3 {
        let err = reg
            .call(
                "edit_file",
                &json!({"path": "a.py", "old_string": "a = 99", "new_string": "a = 100"}),
                &ctx(&p),
            )
            .unwrap_err()
            .to_string();
        if n == 3 {
            assert!(err.contains("falha #3"), "{err}");
        }
    }
}

#[test]
fn a_repeated_multi_edit_is_reported_as_already_applied() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    reg.host()
        .bind("s-multi-done", std::sync::Arc::new(NoServices));
    std::fs::write(dir.path().join("a.py"), "x = 1\ny = 2\n").unwrap();
    reg.call("read_file", &json!({"path": "a.py"}), &ctx(&p))
        .unwrap();
    let args = json!({
        "path": "a.py",
        "edits": [
            {"old_string": "x = 1\n", "new_string": "x = 10\n"},
            {"old_string": "y = 2\n", "new_string": "y = 20\n"}
        ]
    });
    reg.call("multi_edit", &args, &ctx(&p)).unwrap();
    let again = reg.call("multi_edit", &args, &ctx(&p)).unwrap();
    assert!(again.contains("já aplicado"), "{again}");
    let text = std::fs::read_to_string(dir.path().join("a.py")).unwrap();
    assert_eq!(text, "x = 10\ny = 20\n");
}

#[test]
fn a_new_string_found_elsewhere_is_a_miss_not_already_applied() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    reg.host()
        .bind("s-edit-false-done", std::sync::Arc::new(NoServices));
    std::fs::write(
        dir.path().join("a.py"),
        "def f():\n    return None\n\ndef g():\n    x = 2\n    return x\n",
    )
    .unwrap();
    reg.call("read_file", &json!({"path": "a.py"}), &ctx(&p))
        .unwrap();
    // A wrong old_string whose new text happens to exist in g(): this used
    // to come back "já aplicado" while nothing was edited.
    let err = reg
        .call(
            "edit_file",
            &json!({"path": "a.py", "old_string": "    y = 1\n", "new_string": "    x = 2\n"}),
            &ctx(&p),
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("já aparece em"), "{err}");
    assert!(!err.contains("já aplicado"), "{err}");
    // multi_edit no longer skips it silently either.
    let err = reg
        .call(
            "multi_edit",
            &json!({"path": "a.py", "edits": [{"old_string": "    y = 1\n", "new_string": "    x = 2\n"}]}),
            &ctx(&p),
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("edits[0]"), "{err}");

    // An append re-sent in the same session does not duplicate the new line.
    std::fs::write(dir.path().join("b.py"), "a = 1\n").unwrap();
    reg.call("read_file", &json!({"path": "b.py"}), &ctx(&p))
        .unwrap();
    let append = json!({"path": "b.py", "old_string": "a = 1\n", "new_string": "a = 1\nb = 2\n"});
    reg.call("edit_file", &append, &ctx(&p)).unwrap();
    let again = reg.call("edit_file", &append, &ctx(&p)).unwrap();
    assert!(again.contains("já aplicado"), "{again}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("b.py")).unwrap(),
        "a = 1\nb = 2\n"
    );
}

#[test]
fn a_no_op_edit_in_a_multi_edit_is_skipped_and_the_rest_lands() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    reg.host()
        .bind("s-multi-noop", std::sync::Arc::new(NoServices));
    std::fs::write(dir.path().join("a.go"), "a := 1\nb := 2\n").unwrap();
    reg.call("read_file", &json!({"path": "a.go"}), &ctx(&p))
        .unwrap();
    let args = json!({
        "path": "a.go",
        "edits": [
            {"old_string": "a := 1\n", "new_string": "a := 10\n"},
            {"old_string": "b := 2\n", "new_string": "b := 2\n"}
        ]
    });
    let out = reg.call("multi_edit", &args, &ctx(&p)).unwrap();
    assert!(out.contains("edits[1] ignorada"), "{out}");
    let text = std::fs::read_to_string(dir.path().join("a.go")).unwrap();
    assert_eq!(text, "a := 10\nb := 2\n");
    let only_noop = json!({"path": "a.go", "edits": [{"old_string": "b", "new_string": "b"}]});
    assert!(reg.call("multi_edit", &only_noop, &ctx(&p)).is_err());
}

#[test]
fn a_negative_offset_reads_the_tail_and_outline_lists_symbols() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    std::fs::write(
        dir.path().join("a.py"),
        "def alpha():\n    return 1\n\ndef beta():\n    return 2\n",
    )
    .unwrap();
    let tail = reg
        .call(
            "read_file",
            &json!({"path": "a.py", "offset": -2}),
            &ctx(&p),
        )
        .unwrap();
    assert!(tail.contains("4\tdef beta():"), "{tail}");
    assert!(tail.contains("5\t    return 2"), "{tail}");
    assert!(!tail.contains("def alpha"), "{tail}");

    let outline = reg
        .call(
            "read_file",
            &json!({"path": "a.py", "outline": true}),
            &ctx(&p),
        )
        .unwrap();
    assert!(
        outline.contains("def alpha():") && outline.contains("def beta():"),
        "{outline}"
    );
    assert!(
        !outline.contains("return 1"),
        "outline must not include bodies: {outline}"
    );
}

#[test]
fn a_powershell_script_with_accents_gets_a_bom() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    reg.host()
        .bind("s-ps1-bom", std::sync::Arc::new(NoServices));
    let out = reg
        .call(
            "write_file",
            &json!({"path": "coleta.ps1", "content": "Write-Output 'Usuário'\n"}),
            &ctx(&p),
        )
        .unwrap();
    assert!(out.contains("BOM UTF-8"), "{out}");
    let bytes = std::fs::read(dir.path().join("coleta.ps1")).unwrap();
    assert!(bytes.starts_with(b"\xEF\xBB\xBF"));
    assert!(bytes.ends_with("Usuário'\n".as_bytes()));
    // An edit keeps it a single BOM.
    reg.call(
        "edit_file",
        &json!({"path": "coleta.ps1", "old_string": "Usuário", "new_string": "Usuário ok"}),
        &ctx(&p),
    )
    .unwrap();
    let bytes = std::fs::read(dir.path().join("coleta.ps1")).unwrap();
    assert!(bytes.starts_with(b"\xEF\xBB\xBF") && !bytes[3..].starts_with(b"\xEF\xBB\xBF"));
    // Plain ASCII, or another kind of file: written as given.
    reg.call(
        "write_file",
        &json!({"path": "a.ps1", "content": "Write-Output 'ok'\n"}),
        &ctx(&p),
    )
    .unwrap();
    assert!(!std::fs::read(dir.path().join("a.ps1"))
        .unwrap()
        .starts_with(b"\xEF\xBB\xBF"));
    reg.call(
        "write_file",
        &json!({"path": "nota.txt", "content": "Usuário\n"}),
        &ctx(&p),
    )
    .unwrap();
    assert!(!std::fs::read(dir.path().join("nota.txt"))
        .unwrap()
        .starts_with(b"\xEF\xBB\xBF"));
}

#[test]
fn write_file_needs_a_full_read_unless_forced() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    reg.host()
        .bind("s-full-read", std::sync::Arc::new(NoServices));
    std::fs::write(dir.path().join("a.txt"), "um\ndois\ntres\n").unwrap();
    reg.host().note_read(dir.path().join("a.txt").as_path());
    reg.call("read_file", &json!({"path": "a.txt", "limit": 1}), &ctx(&p))
        .unwrap();

    let err = reg
        .call(
            "write_file",
            &json!({"path": "a.txt", "content": "novo\n"}),
            &ctx(&p),
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("leia o arquivo inteiro"), "{err}");

    reg.call(
        "write_file",
        &json!({"path": "a.txt", "content": "novo\n", "force": true}),
        &ctx(&p),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "novo\n"
    );
}

#[test]
fn replace_files_previews_and_applies_all_or_nothing() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    reg.host()
        .bind("s-replace", std::sync::Arc::new(NoServices));
    std::fs::write(dir.path().join("a.py"), "cor = 'azul'\n").unwrap();
    std::fs::write(dir.path().join("b.py"), "cor = 'azul'\n").unwrap();
    for f in ["a.py", "b.py"] {
        reg.call("read_file", &json!({"path": f}), &ctx(&p))
            .unwrap();
    }
    let edits = json!([
        {"path": "a.py", "old_string": "'azul'", "new_string": "'verde'"},
        {"path": "b.py", "old_string": "'azul'", "new_string": "'verde'"}
    ]);
    let preview = reg
        .call(
            "replace_files",
            &json!({"edits": edits, "preview": true}),
            &ctx(&p),
        )
        .unwrap();
    assert!(
        preview.contains("prévia") && preview.contains("[diff]"),
        "{preview}"
    );
    assert!(std::fs::read_to_string(dir.path().join("a.py"))
        .unwrap()
        .contains("azul"));

    reg.call("replace_files", &json!({"edits": edits}), &ctx(&p))
        .unwrap();
    for f in ["a.py", "b.py"] {
        assert!(std::fs::read_to_string(dir.path().join(f))
            .unwrap()
            .contains("verde"));
    }
}

/// apply_patch: several files in one call, all or nothing; a file never read
/// cannot be changed; a path the policy forbids stops the whole patch.
#[test]
fn apply_patch_is_all_or_nothing_and_follows_the_edit_rules() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::Bypass);
    let reg = Registry::new();
    reg.host().bind("s-patch", std::sync::Arc::new(NoServices));
    std::fs::write(dir.path().join("a.py"), "def f():\n    return 1\n").unwrap();
    std::fs::write(dir.path().join("b.py"), "x = 1\n").unwrap();
    for f in ["a.py", "b.py"] {
        reg.call("read_file", &serde_json::json!({"path": f}), &ctx(&p))
            .unwrap();
    }
    // One hunk does not match: nothing changes, not even the good one.
    let bad = "*** Begin Patch\n*** Update File: a.py\n-    return 1\n+    return 2\n*** Update File: b.py\n-y = 9\n+y = 10\n*** End Patch\n";
    assert!(reg
        .call("apply_patch", &serde_json::json!({"patch": bad}), &ctx(&p))
        .is_err());
    assert!(std::fs::read_to_string(dir.path().join("a.py"))
        .unwrap()
        .contains("return 1"));
    // All good: both change, one file added, one deleted.
    let good = "*** Begin Patch\n*** Update File: a.py\n@@ def f():\n-    return 1\n+    return 2\n*** Add File: novo.txt\n+oi\n*** Delete File: b.py\n*** End Patch\n";
    let out = reg
        .call("apply_patch", &serde_json::json!({"patch": good}), &ctx(&p))
        .unwrap();
    assert!(
        out.contains("M a.py") && out.contains("A novo.txt") && out.contains("D b.py"),
        "{out}"
    );
    assert!(std::fs::read_to_string(dir.path().join("a.py"))
        .unwrap()
        .contains("return 2"));
    assert!(!dir.path().join("b.py").exists());
    // Never read: refused like edit_file.
    std::fs::write(dir.path().join("c.py"), "z = 1\n").unwrap();
    let unread = "*** Begin Patch\n*** Update File: c.py\n-z = 1\n+z = 2\n*** End Patch\n";
    let e = reg
        .call(
            "apply_patch",
            &serde_json::json!({"patch": unread}),
            &ctx(&p),
        )
        .unwrap_err();
    assert!(e.to_string().contains("read_file"), "{e}");
    // A forbidden path anywhere in the patch stops all of it.
    let mut strict = policy(dir.path(), Mode::Bypass);
    strict.rules = vec![zerith_security::Rule::parse(
        zerith_security::RuleKind::Deny,
        "apply_patch(segredo.txt)",
    )
    .unwrap()];
    let two =
        "*** Begin Patch\n*** Add File: ok.txt\n+a\n*** Add File: segredo.txt\n+b\n*** End Patch\n";
    assert!(reg
        .call(
            "apply_patch",
            &serde_json::json!({"patch": two}),
            &ctx(&strict)
        )
        .is_err());
    assert!(!dir.path().join("ok.txt").exists() && !dir.path().join("segredo.txt").exists());
}

#[test]
fn an_edit_that_breaks_json_is_refused_and_the_file_stays_whole() {
    let dir = scratch();
    let p = policy(dir.path(), Mode::AcceptEdits);
    let (r, c) = (Registry::new(), ctx(&p));
    r.call(
        "write_file",
        &json!({"path": "cfg.json", "content": "{\"a\": 1}"}),
        &c,
    )
    .unwrap();
    let err = r
        .call(
            "edit_file",
            &json!({"path": "cfg.json", "old_string": "1}", "new_string": "1,}"}),
            &c,
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("JSON inválido na linha 1"), "{err}");
    let disk = std::fs::read_to_string(dir.path().join("cfg.json")).unwrap();
    assert_eq!(disk, "{\"a\": 1}");
    let patch = "*** Begin Patch\n*** Add File: b.toml\n+x = \n*** End Patch\n";
    assert!(r.call("apply_patch", &json!({"patch": patch}), &c).is_err());
    assert!(!dir.path().join("b.toml").exists());
}

/// Uma regra no nome antigo vale para a ação equivalente da ferramenta nova
/// (e uma regra no nome novo vale para o antigo).
#[test]
fn a_rule_on_an_old_name_applies_to_the_new_tool() {
    let dir = scratch();
    std::fs::write(
        dir.path().join("a.rs"),
        "fn main() {}
",
    )
    .unwrap();
    let mut p = policy(dir.path(), Mode::Bypass);
    p.rules.push(
        zerith_security::Rule::parse(zerith_security::RuleKind::Deny, "lsp_symbols").unwrap(),
    );
    let r = Registry::new();
    let c = ctx(&p);
    let symbols = json!({"action": "symbols", "path": "a.rs"});
    let (v, _) = r.authorize("lsp", &symbols, &c).unwrap();
    assert!(matches!(v, Verdict::Deny(_)), "{v:?}");
    let (v, _) = r
        .authorize("lsp_symbols", &json!({"path": "a.rs"}), &c)
        .unwrap();
    assert!(matches!(v, Verdict::Deny(_)), "{v:?}");
    // Outra ação da mesma ferramenta não é atingida.
    let diag = json!({"action": "diagnostics", "path": "a.rs"});
    assert_eq!(r.authorize("lsp", &diag, &c).unwrap().0, Verdict::Allow);

    let mut p = policy(dir.path(), Mode::Bypass);
    p.rules
        .push(zerith_security::Rule::parse(zerith_security::RuleKind::Deny, "lsp").unwrap());
    let c = ctx(&p);
    let (v, _) = r
        .authorize("lsp_definition", &json!({"path": "a.rs"}), &c)
        .unwrap();
    assert!(matches!(v, Verdict::Deny(_)), "{v:?}");
}

/// Tamanho do que vai ao modelo: ferramentas anunciadas e caracteres de
/// descrição + parâmetros JSON (`--nocapture` mostra os números).
#[test]
fn announced_schema_size() {
    let r = Registry::new();
    let specs = r.specs();
    let chars: usize = specs
        .iter()
        .map(|s| s.description.chars().count() + s.parameters.to_string().chars().count())
        .sum();
    println!("ferramentas: {} · schema: {chars} caracteres", specs.len());
}

#[test]
fn read_file_cap_matches_100k_and_msys_paths_normalize() {
    assert_eq!(crate::output_cap("read_file"), crate::READ_OUTPUT_CAP_CHARS);
    assert_eq!(crate::output_cap("shell"), crate::OUTPUT_CAP_CHARS);

    let tmp = Path::new("/win/temp");
    assert_eq!(
        crate::normalize_msys_path("/tmp/smoke.json", tmp),
        Some(tmp.join("smoke.json"))
    );
    assert_eq!(
        crate::normalize_msys_path("/tmp", tmp),
        Some(tmp.to_path_buf())
    );
    assert_eq!(
        crate::normalize_msys_path("/c/Users/Joao/app.py", tmp),
        Some(PathBuf::from(r"C:\Users\Joao\app.py"))
    );
    assert_eq!(crate::normalize_msys_path("relative/file.py", tmp), None);
}
