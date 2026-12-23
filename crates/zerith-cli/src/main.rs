//! `zerith` — the binary. Phase 1 surface: version, paths, sessions, memory.
//!
//! Arguments are parsed by hand: six subcommands do not justify a dependency,
//! and an agent harness that shells out to itself should start fast.

mod args;
mod cmds;
mod daemon;
mod daemon_workflows;
mod headless;
mod media_cmd;
mod mobile;
mod net_events;
mod schema;
mod server;
mod signals;
mod telegram;
mod ui;

use std::process::ExitCode;
use zerith_core::{secrets, Paths, Settings};
use zerith_importers::{detect, import, import_jsonl, ImportReport};
use zerith_memory::{Confidence, FactKind, MemoryBackend, Scope, SqliteMemory};
use zerith_providers::{Cancel, ChatMessage, ChatRequest, Client, ProviderError};
use zerith_runtime::guards::Guards;
use zerith_runtime::plan::{parse_plan, run_plan};
use zerith_runtime::{run_agent_turn, AgentOptions, RunError, RunEvent, TurnContext, TurnReport};
use zerith_security::{redact, Action, Policy, Verdict, PRESETS};
use zerith_sessions::{NewMessage, Role, SessionSource, Store, TaskState};
use zerith_skills::catalog;
use zerith_skills::{discover, scan, Library, Status};
use zerith_tools::{CallCtx, Registry};

use crate::args::{
    parse_chat, parse_import_external, parse_import_hermes, parse_rename, parse_repl,
    select_session, SessionArgs, Target,
};
use crate::headless::{load_settings, provider_config, resolve_model, ExitWith};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = run(&args);
    // An Obscura server a command started dies with the command.
    zerith_tools::stop_obscura();
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // An error string can carry a response body, and a response body
            // can carry the key that was sent. Redact on the way out.
            eprintln!("zerith: {}", redact(&e.to_string()));
            // A signal that stopped the run decides the exit code (130/143).
            let code = e.downcast_ref::<ExitWith>().map_or(1, |x| x.0);
            ExitCode::from(code)
        }
    }
}

/// `%USERPROFILE%` on Windows, `$HOME` elsewhere: where the CLIs write the
/// credentials `zerith login --import` reads.
fn home_dir() -> std::path::PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default()
}

/// The skills and official plugins that ship beside this executable (for the
/// installer's copy in `bundled-tools`, the app's), prepared as the window
/// does when it opens: a machine that only runs the CLI gets them too, and
/// gets them refreshed after `zerith update`.
fn seed_bundled(paths: &Paths) {
    let (skills, plugins) = (paths.bundled_skills(), paths.bundled_plugins());
    if skills.is_none() && plugins.is_none() {
        return;
    }
    for problem in
        zerith_runtime::bundled::seed(paths.root(), skills.as_deref(), plugins.as_deref())
    {
        eprintln!("zerith: {problem}");
    }
}

fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(res) = cmds::maybe_serve_askpass() {
        return res;
    }
    let Some(cmd) = args.first().map(String::as_str) else {
        println!("{}", ui::render_usage(ui::ColorMode::detect()));
        return Ok(());
    };
    if matches!(cmd, "-h" | "--help" | "help") {
        println!("{}", ui::render_usage(ui::ColorMode::detect()));
        return Ok(());
    }
    if cmd == "ui-preview" {
        print!("{}", ui::render_demo(ui::ColorMode::detect()));
        return Ok(());
    }
    let paths = Paths::resolve();
    seed_bundled(&paths);
    if args::is_headless(args) {
        let r = headless::run(&paths, args);
        zerith_tools::close_browser_if_launched();
        return r;
    }

    match (cmd, args.get(1).map(String::as_str)) {
        ("config", _) => config_cmd(&paths, args)?,
        ("secret", _) => secret_cmd(args)?,
        ("version", _) | ("--version", _) | ("-V", _) => {
            println!(
                "{} {} — {}",
                zerith_core::NAME,
                zerith_core::VERSION,
                zerith_core::TAGLINE
            );
        }
        ("paths", _) => {
            println!("root  {}", paths.root().display());
            println!("db    {}", paths.db().display());
            println!("skills {}", paths.skills().display());
        }
        ("policy", _) => policy(&paths, args)?,
        ("bench", _) => bench()?,
        ("backup", _) => backup(&paths, args)?,
        ("restore", _) => restore(&paths, args)?,
        ("doctor", _) => cmds::doctor(&paths, args)?,
        ("update", _) => cmds::update_cmd(&paths, args)?,
        ("connect", _) => cmds::connect_cmd(&paths, args)?,
        ("session", Some("list")) => {
            let limit = flag_usize(args, "--limit").unwrap_or(50);
            let store = Store::open(paths.db())?;
            let rows = store.list_sessions(limit)?;
            if rows.is_empty() {
                println!("(no sessions)");
            }
            for s in rows {
                println!("{}  {:>6}  {}", s.id, s.source.as_str(), s.title);
            }
        }
        ("session", Some("new")) => {
            let title = args.get(2).cloned().unwrap_or_else(|| "untitled".into());
            let store = Store::open(paths.db())?;
            let s = store.create_session(&title, SessionSource::Native)?;
            println!("{}", s.id);
        }
        ("session", Some("rename")) => {
            let (key, title) = parse_rename(args)?;
            let store = Store::open(paths.db())?;
            let s = store.resolve_session(&key)?;
            store.rename_session(&s.id, &title)?;
            println!("{} agora se chama {:?}", s.id, title.trim());
        }
        ("session" | "sessions", Some("scrub")) => cmds::scrub_cmd(&paths, args)?,
        ("session", Some("show")) => {
            let key = args.get(2).ok_or("session show needs an id or name")?;
            let store = Store::open(paths.db())?;
            let s = store.resolve_session(key)?;
            let id = &s.id;
            println!("# {} ({})", s.title, s.id);
            println!("source      {}", s.source.as_str());
            println!("created_at  {}", s.created_at);
            println!("messages    {}", store.message_count(id)?);
            for m in store.messages(id, 200, 0)? {
                println!("\n[{}] {}", m.role.as_str(), m.content);
            }
        }
        ("providers", _) => providers(&paths, args)?,
        ("usage", _) | ("quota", _) => cmds::usage_cmd(&paths, args)?,
        ("accounts", _) | ("account", _) => cmds::accounts_cmd(&paths, args)?,
        ("login", _) => cmds::login_cmd(&paths, args, &home_dir())?,
        ("routing", _) => cmds::routing_cmd(&paths, args)?,
        ("tokensaver", _) => cmds::tokensaver_cmd(&paths, args)?,
        ("repl", _) => repl(&paths, args)?,
        ("chat", None) => repl(&paths, args)?,
        ("chat", _) => chat(&paths, args)?,
        ("import", Some("hermes")) => import_hermes(&paths, args)?,
        ("import", Some("claude-code" | "codex")) => import_external(&paths, args)?,
        ("import", Some("hermes-skills")) => {
            let home =
                zerith_importers::hermes_setup::hermes_home().ok_or("Hermes não encontrado")?;
            let lib = zerith_skills::Library::open(paths.skills())?;
            let found = zerith_importers::hermes_setup::hermes_skills(&home, &lib);
            let names: Vec<String> = match args.get(2) {
                Some(_) => args[2..].to_vec(),
                None => found.iter().map(|s| s.name.clone()).collect(),
            };
            let r = zerith_importers::hermes_setup::import_hermes_skills(&home, &lib, &names);
            println!(
                "{} skills no Hermes: {} importadas, {} já existiam, {} com erro",
                found.len(),
                r.imported.len(),
                r.existed.len(),
                r.failed.len()
            );
            for f in &r.failed {
                eprintln!("  {f}");
            }
        }
        ("export", _) => cmds::export_cmd(&paths, args)?,
        ("search", _) => cmds::search_cmd(&paths, args)?,
        ("checkpoints", _) => cmds::checkpoints_cmd(&paths, args)?,
        ("rewind", _) => cmds::rewind_cmd(&paths, args)?,
        ("agents", _) => cmds::agents_cmd(&paths, args)?,
        ("import", Some("detect")) => {
            let found = detect();
            if found.is_empty() {
                println!("(no Hermes install found)");
            }
            for s in found {
                println!(
                    "{}  profile={}  tables: sessions={} messages={}",
                    s.path.display(),
                    s.profile,
                    s.sessions_table,
                    s.messages_table
                );
            }
        }
        ("memory", Some(sub)) => memory(&paths, args, sub)?,
        ("skills", _) => skills(&paths, args)?,
        ("tools", _) => tools_cmd(&paths, args)?,
        ("plugin", _) | ("plugins", _) => cmds::plugin_cmd(&paths, args)?,
        ("mcp", _) => cmds::mcp_cmd(&paths, args)?,
        ("plan", _) => plan(&paths, args)?,
        ("schedule", _) => daemon::schedule_cmd(&paths, args)?,
        ("daemon", _) => daemon::daemon_cmd(&paths, args)?,
        ("server", _) => server::cmd(&paths, args)?,
        ("gateway", _) => telegram::cmd(&paths, args)?,
        ("remote", _) => remote_cmd(&paths, args)?,
        ("media", _) => media_cmd::run(&paths, args)?,
        ("mobile", _) => mobile::run(&paths, args)?,
        _ => {
            println!("{}", ui::render_usage(ui::ColorMode::detect()));
            return Err(format!("unknown command: {cmd}").into());
        }
    }
    Ok(())
}

/// Lists the built-in tools, or runs one against the current workspace.
///
/// The catalogue prints every field the spec requires a tool to declare, so a
/// tool that hides its timeout or its permissions stands out immediately.
fn tools_cmd(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let reg = Registry::new();
    match args.get(1).map(String::as_str) {
        None | Some("list") => {
            for t in reg.specs() {
                println!(
                    "{:<14} {:<8} {:<6} {:?}  {}",
                    t.name,
                    t.permission.as_str(),
                    if t.cancellable { "cancel" } else { "block" },
                    t.timeout,
                    t.description
                );
                println!("               returns {}", t.returns);
                println!("               origin  {}  local {}", t.source, t.local);
            }
        }
        Some("call") => {
            let name = args.get(2).ok_or("tools call needs a tool name")?;
            let raw = args.get(3).cloned().unwrap_or_else(|| "{}".to_string());
            let json: serde_json::Value = serde_json::from_str(&raw)?;
            paths.ensure()?;
            let settings = load_settings(paths);
            let workspace = std::env::current_dir().unwrap_or_else(|_| paths.root().to_path_buf());
            let policy = Policy::from_settings(&settings, &workspace)?;
            let memory = SqliteMemory::open(paths.db()).ok();
            let scope = Scope::workspace(&workspace);
            let ctx = CallCtx {
                workspace: &workspace,
                policy: &policy,
                memory: memory.as_ref().map(|m| m as &dyn MemoryBackend),
                scope: Some(&scope),
            };
            println!("{}", reg.call(name, &json, &ctx)?);
        }
        Some(other) => return Err(format!("unknown tools command: {other}").into()),
    }
    Ok(())
}
/// Plan mode: a list of tasks, run in dependency order with a bounded number
/// of workers. Each task becomes its own session, so the transcript of what a
/// subagent did is a conversation the user can read.
/// Shows what the current preset permits, and what it cannot enforce. The
/// second half is the point: a preset that hides its limits is a lie.
fn policy(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let settings = load_settings(paths);
    let workspace = std::env::current_dir().unwrap_or_else(|_| paths.root().to_path_buf());
    let policy = Policy::from_settings(&settings, &workspace)?;
    println!("preset        {}", policy.preset.name);
    println!("sandbox       {}", policy.preset.sandbox.as_str());
    println!("enforcement   {}", policy.enforcement.as_str());
    let jail = zerith_security::jail::report(policy.preset.sandbox);
    println!("plataforma    {}", jail.platform);
    for i in &jail.isolated {
        println!("isolado       {i}");
    }
    for n in &jail.not_isolated {
        println!("NÃO isolado   {n}");
    }
    println!("workspace     {}", policy.workspace.display());
    println!("description   {}", policy.preset.description);
    if args.get(1).map(String::as_str) == Some("check") {
        let path = std::path::PathBuf::from(args.get(2).ok_or("policy check needs a path")?);
        match policy.check(&Action::Write(path)) {
            Verdict::Allow => println!("write         allow"),
            Verdict::Ask(why) => println!("write         ask ({why})"),
            Verdict::Deny(why) => println!("write         deny ({why})"),
        }
    }
    println!(
        "presets       {}",
        PRESETS
            .iter()
            .map(|p| p.name)
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

/// Numbers the user can check, not a claim. Everything runs against a
/// throwaway database, so a benchmark never touches real data.
fn bench() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::Instant;
    // Not the OS temp dir: on this machine it is ACL-restricted and a
    // benchmark that fails on permissions measures nothing.
    let dir = Paths::resolve()
        .root()
        .join(format!("bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("bench.db");

    let t = Instant::now();
    let store = Store::open(&db)?;
    println!(
        "db_open_and_migrate   {:>8.2} ms",
        t.elapsed().as_secs_f64() * 1e3
    );

    let session = store.create_session("bench", SessionSource::Native)?;
    let t = Instant::now();
    for i in 0..1000 {
        store.append(
            &session.id,
            &NewMessage::new(Role::User, format!("mensagem {i}")),
        )?;
    }
    let insert = t.elapsed().as_secs_f64() * 1e3;
    println!(
        "append_1000_messages  {insert:>8.2} ms  ({:.2} ms each)",
        insert / 1000.0
    );

    let t = Instant::now();
    let page = store.messages(&session.id, 50, 0)?;
    println!(
        "page_50_messages      {:>8.2} ms  ({} rows)",
        t.elapsed().as_secs_f64() * 1e3,
        page.len()
    );

    let mem = SqliteMemory::open(&db)?;
    let scope = Scope::user("bench");
    for i in 0..200 {
        mem.remember(
            &scope,
            FactKind::Fact,
            &format!("fato {i}"),
            Confidence::Confirmed,
            None,
        )?;
    }
    let t = Instant::now();
    let hits = mem.recall(&scope, "fato", 12)?;
    println!(
        "recall_200_facts      {:>8.2} ms  ({} hits)",
        t.elapsed().as_secs_f64() * 1e3,
        hits.len()
    );

    // The whole file, so the number is about the data and not about caching
    // one row.
    let bytes = std::fs::metadata(&db)?.len();
    println!("db_size               {:>8} bytes", bytes);
    // Resident memory after the load. Wall time above is the CPU proxy: this
    // host has no portable CPU-time call in std, and a number invented from
    // nothing would be worse than a documented proxy.
    match rss_bytes() {
        Some(rss) => println!("rss_after_load        {:>8} KB", rss / 1024),
        None => println!("rss_after_load        (not measurable here)"),
    }
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Resident set size, in bytes.
///
/// Windows is read through PowerShell because the alternative is a hand-written
/// FFI struct for one benchmark line. The cost is ~200 ms once, not per turn.
fn rss_bytes() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        let script = format!("(Get-Process -Id {}).WorkingSet64", std::process::id());
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", script.as_str()])
            .output()
            .ok()?;
        String::from_utf8(out.stdout).ok()?.trim().parse().ok()
    }
    #[cfg(not(target_os = "windows"))]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some(kb * 1024);
            }
        }
        None
    }
}
/// Consistent copy through the SQLite backup API. Copying a live WAL file with
/// the filesystem would produce a database that only sometimes opens.
fn backup(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    paths.ensure()?;
    let target = match flag_value(args, "--to") {
        Some(p) => std::path::PathBuf::from(p),
        None => {
            let stamp = zerith_sessions::migrations::now_ms();
            paths.backups().join(format!("zerith-{stamp}.db"))
        }
    };
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let store = Store::open(paths.db())?;
    store.backup_to(&target)?;
    println!("{}", target.display());
    Ok(())
}

/// Replaces the database with a backup, after checking the backup opens and
/// passes `integrity_check`. The current database is copied aside first, so a
/// bad restore is a mistake the user can undo.
fn restore(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let from = args.get(1).ok_or("restore needs a backup file")?;
    paths.ensure()?;
    let candidate = Store::open(from)?;
    if !candidate.integrity_ok()? {
        return Err("the backup failed integrity_check; nothing was replaced".into());
    }
    if paths.db().exists() {
        let stamp = zerith_sessions::migrations::now_ms();
        Store::open(paths.db())?
            .backup_to(paths.backups().join(format!("before-restore-{stamp}.db")))?;
    }
    drop(candidate);
    std::fs::copy(from, paths.db())?;
    println!("restored {} into {}", from, paths.db().display());
    Ok(())
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn plan(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let sub = args.get(1).map(String::as_str).unwrap_or("list");
    paths.ensure()?;
    match sub {
        "list" => {
            let store = Store::open(paths.db())?;
            let plans = store.unfinished_plans()?;
            if plans.is_empty() {
                println!("(no unfinished plans)");
            }
            for p in plans {
                let tasks = store.tasks(&p)?;
                let done = tasks.iter().filter(|t| t.state == TaskState::Done).count();
                println!("{p}  {done}/{} done", tasks.len());
            }
        }
        "run" => {
            let file = args
                .get(2)
                .ok_or("plan run needs a file (use - for stdin)")?;
            let text = if file == "-" {
                let mut buf = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
                buf
            } else {
                std::fs::read_to_string(file)?
            };
            // The profile's subagent cap; `--agents` overrides it.
            let mut agents = zerith_runtime::active_profile().limits().max_subagents;
            let mut model = std::env::var("ZERITH_MODEL").unwrap_or_default();
            let mut i = 3;
            while i < args.len() {
                match args[i].as_str() {
                    "--agents" => {
                        agents = args.get(i + 1).ok_or("--agents needs a number")?.parse()?;
                        i += 2;
                    }
                    "--model" => {
                        model = args.get(i + 1).ok_or("--model needs an id")?.clone();
                        i += 2;
                    }
                    _ => i += 1,
                }
            }
            let plan_id = format!("plan-{}", zerith_sessions::plan::task_id_seed());
            let tasks = parse_plan(&plan_id, &text);
            if tasks.is_empty() {
                return Err("the plan is empty".into());
            }
            let store = Store::open(paths.db())?;
            store.create_plan(&plan_id, &tasks)?;
            println!(
                "plan {plan_id}: {} task(s), up to {agents} agent(s)",
                tasks.len()
            );
            let report = run_plan(
                &paths.db(),
                &plan_id,
                &model,
                agents,
                Some(Scope::workspace(
                    &std::env::current_dir().unwrap_or_default(),
                )),
                |task, state| println!("  {}  {}", state.as_str(), task.title),
            )?;
            println!(
                "done {}  failed {}  skipped {}",
                report.done, report.failed, report.skipped
            );
            if report.failed > 0 || report.skipped > 0 {
                return Err("the plan did not finish cleanly".into());
            }
        }
        other => return Err(format!("unknown plan command: {other}").into()),
    }
    Ok(())
}

fn memory(paths: &Paths, args: &[String], sub: &str) -> Result<(), Box<dyn std::error::Error>> {
    if cmds::memory_admin(paths, args)? {
        return Ok(());
    }
    let mem = SqliteMemory::open(paths.db())?;
    match sub {
        "remember" => {
            let scope = Scope(
                args.get(2)
                    .cloned()
                    .ok_or("memory remember needs a scope")?,
            );
            let text = args.get(3).cloned().ok_or("memory remember needs text")?;
            let confidence = if args.iter().any(|a| a == "--inferred") {
                Confidence::Inferred
            } else {
                Confidence::Confirmed
            };
            let id = mem.remember(&scope, FactKind::Fact, &text, confidence, Some("cli"))?;
            println!("{id}");
        }
        "recall" => {
            let scope = Scope(args.get(2).cloned().ok_or("memory recall needs a scope")?);
            let query = args.get(3).cloned().ok_or("memory recall needs a query")?;
            let hits = mem.recall(&scope, &query, 20)?;
            if hits.is_empty() {
                println!("(nothing found)");
            }
            for h in hits {
                println!("{:>5}  {:.3}  {}", h.fact.id, h.score, h.fact.text);
            }
        }
        "list" => {
            let scope = Scope(args.get(2).cloned().ok_or("memory list needs a scope")?);
            for f in mem.list(&scope, 100)? {
                println!(
                    "{:>5}  {}  {}  {}",
                    f.id,
                    f.confidence.as_str(),
                    f.kind.as_str(),
                    f.text
                );
            }
        }
        "forget" => {
            let id: i64 = args.get(2).ok_or("memory forget needs an id")?.parse()?;
            mem.forget(id)?;
            println!("forgotten {id}");
        }
        "edit" => {
            let id: i64 = args.get(2).ok_or("memory edit needs an id")?.parse()?;
            let text = args.get(3).cloned().ok_or("memory edit needs text")?;
            mem.update(id, &text)?;
            // The person wrote it: it is now a confirmed fact.
            mem.confirm(id)?;
            println!("{id} atualizado");
        }
        "curate" => {
            // Mostra o plano; só aplica com --yes ou com "s" na confirmação.
            let mut plan =
                zerith_memory::curate::plan(&mem, zerith_sessions::migrations::now_ms())?;
            // Repetições e contradições com outras palavras: o modelo propõe
            // as fusões, que entram no mesmo plano para revisar.
            let settings = zerith_core::Settings::load(paths, None).settings;
            match zerith_runtime::learn::add_model_merges(
                &mem,
                &settings,
                None,
                &mut plan,
                &zerith_providers::Cancel::default(),
            ) {
                Ok(0) => {}
                Ok(n) => {
                    eprintln!("zerith: o modelo propôs {n} fusão(ões) de fatos do mesmo assunto")
                }
                Err(e) => eprintln!(
                    "zerith: consolidação pelo modelo falhou ({e}); segue o plano por semelhança"
                ),
            }
            if plan.is_empty() {
                println!("memória em ordem: nada para fundir ou arquivar");
                return Ok(());
            }
            println!("Plano de curadoria da memória:");
            for l in plan.lines() {
                println!("  {l}");
            }
            let yes = args.iter().any(|a| a == "--yes" || a == "-y");
            if !yes {
                use std::io::Write;
                if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                    println!("nada aplicado (use --yes para aplicar sem perguntar)");
                    return Ok(());
                }
                eprint!("Aplicar? Arquivar é reversível (zerith memory unarchive <id>). [s/N] ");
                let _ = std::io::stderr().flush();
                let mut ans = String::new();
                std::io::stdin().read_line(&mut ans)?;
                if !matches!(
                    ans.trim().to_lowercase().as_str(),
                    "s" | "sim" | "y" | "yes"
                ) {
                    println!("nada aplicado");
                    return Ok(());
                }
            }
            let done = zerith_memory::curate::apply(&mem, &plan)?;
            println!("{} fusão(ões), {} arquivado(s)", done.merged, done.archived);
        }
        "unarchive" => {
            let id: i64 = args
                .get(2)
                .ok_or("memory unarchive precisa de um id")?
                .parse()?;
            if mem.unarchive(id)? {
                println!("{id} de volta à memória");
            } else {
                println!("{id} não estava arquivado");
            }
        }
        "pages" => {
            let action = args.get(2).map(String::as_str).unwrap_or("list");
            match action {
                "list" => {
                    let scope = Scope(args.get(3).cloned().unwrap_or_else(|| "*".into()));
                    let pages = mem.list_pages(&scope)?;
                    if pages.is_empty() {
                        println!("(nenhuma página viva)");
                    }
                    for p in pages {
                        let flag = if p.dirty { " [desatualizada]" } else { "" };
                        println!(
                            "{:>4}  {} / {}  ({}){}",
                            p.id, p.scope, p.slug, p.title, flag
                        );
                    }
                }
                "show" => {
                    let scope = args
                        .get(3)
                        .ok_or("memory pages show needs <scope> <slug>")?;
                    let slug = args
                        .get(4)
                        .ok_or("memory pages show needs <scope> <slug>")?;
                    match mem.get_page(scope, slug)? {
                        Some(p) => {
                            println!("# {} ({} / {})\n\n{}", p.title, p.scope, p.slug, p.content);
                        }
                        None => println!("página não encontrada"),
                    }
                }
                "refresh" => {
                    let scope = args
                        .get(3)
                        .ok_or("memory pages refresh needs <scope> <slug>")?;
                    let slug = args
                        .get(4)
                        .ok_or("memory pages refresh needs <scope> <slug>")?;
                    let flag_val = |name: &str| -> Option<String> {
                        args.iter()
                            .position(|a| a == name)
                            .and_then(|i| args.get(i + 1))
                            .cloned()
                    };
                    let existing = mem.get_page(scope, slug)?;
                    let title = flag_val("--title")
                        .or_else(|| existing.as_ref().map(|p| p.title.clone()))
                        .unwrap_or_else(|| slug.to_string());
                    let query = flag_val("--query")
                        .or_else(|| existing.as_ref().map(|p| p.source_query.clone()))
                        .unwrap_or_default();
                    let p = mem.refresh_page_deterministic(scope, slug, &title, &query)?;
                    println!("atualizada #{} ({} / {})", p.id, p.scope, p.slug);
                }
                other => return Err(format!("unknown memory pages action: {other}").into()),
            }
        }
        "export" => {
            let scope = Scope(args.get(2).cloned().ok_or("memory export needs a scope")?);
            let facts = mem.export(&scope)?;
            println!("{}", serde_json::to_string_pretty(&facts)?);
        }
        "semantic-status" => {
            let stats = mem.semantic_stats()?;
            println!(
                "sqlite-vec  {}",
                stats.vec_version.as_deref().unwrap_or("indisponível")
            );
            println!(
                "fatos       {}/{} indexados",
                stats.indexed_facts, stats.total_active_facts
            );
            println!(
                "modelo DB   {}",
                stats.model.as_deref().unwrap_or("(nenhum vetor gravado)")
            );
            let local = zerith_memory::semantic::inspect_local_cache(paths.root());
            if local.enabled {
                println!("cache dir   {}", local.cache_dir.display());
                println!(
                    "embedder    {} ({})",
                    zerith_memory::semantic::DEFAULT_MODEL_ID,
                    if local.embedder_cached {
                        "em cache (offline)"
                    } else {
                        "não baixado — rode `zerith memory semantic-init`"
                    }
                );
                println!(
                    "reranker    {} ({})",
                    zerith_memory::semantic::DEFAULT_RERANKER_ID,
                    if local.reranker_cached {
                        "em cache (offline)"
                    } else {
                        "não baixado — rode `zerith memory semantic-init`"
                    }
                );
            } else {
                println!("fastembed   desativado na compilação");
            }
        }
        "semantic-init" => {
            let local = zerith_memory::semantic::inspect_local_cache(paths.root());
            println!(
                "Baixando modelos ONNX offline em {}...",
                local.cache_dir.display()
            );
            let (cache_dir, total_indexed, stats) =
                zerith_memory::semantic::init_local_models_and_backfill(paths.root(), &paths.db())?;
            println!(
                "Pronto ({}): {total_indexed} novos vetores gravados ({}/{} ativos indexados).",
                cache_dir.display(),
                stats.indexed_facts,
                stats.total_active_facts
            );
        }
        _ => return Err(format!("unknown memory command: {sub}").into()),
    }
    Ok(())
}

/// `zerith config show`: every merged key with the layer it came from.
fn config_cmd(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    match args.get(1).map(String::as_str) {
        None | Some("show") => {
            let cwd = std::env::current_dir().ok();
            let loaded = Settings::load(paths, cwd.as_deref());
            println!("# usuário  {}", paths.settings().display());
            if let Some(d) = &cwd {
                println!("# projeto  {}", d.join(".zerith").display());
            }
            for (k, v, src) in loaded.entries() {
                println!("{k:<36} {v:<32} [{src}]");
            }
            for e in &loaded.errors {
                eprintln!("zerith: {e}");
            }
        }
        // `get`: one key of the merged view, with the layer it came from.
        Some("get") => {
            let key = args.get(2).ok_or("uso: zerith config get <chave>")?;
            let cwd = std::env::current_dir().ok();
            let loaded = Settings::load(paths, cwd.as_deref());
            let hit = loaded.entries().into_iter().find(|(k, _, _)| k == key);
            match hit {
                Some((_, v, src)) => println!("{v}  [{src}]"),
                // Not written in any file: the built-in default, read off the
                // serialized default Settings.
                None => match Settings::default_value(key) {
                    Some(v) => println!("{v}  [default]"),
                    None => {
                        return Err(format!(
                            "{key}: chave desconhecida (veja `zerith config show`)"
                        )
                        .into())
                    }
                },
            }
        }
        // `set`/`unset`: the user file only, validated before it is written.
        Some(sub @ ("set" | "unset")) => {
            let key = args
                .get(2)
                .ok_or("uso: zerith config set <chave> <valor> | unset <chave>")?;
            let value = if sub == "set" {
                Some(
                    args.get(3)
                        .map(String::as_str)
                        .ok_or("uso: zerith config set <chave> <valor>")?,
                )
            } else {
                None
            };
            if key.to_ascii_lowercase().contains("key") && !key.ends_with("_ref") {
                return Err(
                    "chaves de API ficam no cofre: zerith secret set <nome> (o settings guarda só o nome, em api_key_ref)".into(),
                );
            }
            let old = Settings::set_user_key(paths, key, value)?;
            let was = old.map_or("(padrão)".to_string(), |v| v.to_string());
            match value {
                Some(v) => println!("{key}: {was} -> {v}  [{}]", paths.settings().display()),
                None => println!("{key}: {was} -> (padrão)  [{}]", paths.settings().display()),
            }
        }
        Some(other) => return Err(format!("unknown config command: {other}").into()),
    }
    Ok(())
}

/// `zerith secret set|get|delete <name> | list | backend`. `set` reads the
/// value from stdin when not given, so it stays out of shell history.
fn secret_cmd(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let choice = secrets::active();
    let out = secret_cmd_with(args, choice, &mut std::io::stdin().lock())?;
    print!("{out}");
    Ok(())
}

/// [`secret_cmd`] with the backend and stdin injected; returns what to print.
fn secret_cmd_with(
    args: &[String],
    choice: &secrets::Choice,
    stdin: &mut dyn std::io::BufRead,
) -> Result<String, Box<dyn std::error::Error>> {
    use secrets::{Backend, SecretStore};
    let store = &choice.backend;
    let multiline = args.iter().any(|a| a == "--multiline");
    let pos: Vec<&String> = args.iter().filter(|a| *a != "--multiline").collect();
    let sub = pos.get(1).map(|s| s.as_str());
    let where_ = match store {
        Backend::File(_) => "no backend de arquivo",
        _ => "no cofre do sistema",
    };
    if sub == Some("list") {
        if *store == Backend::Os {
            return Err("o cofre do sistema não enumera os segredos do Zerith; \
                 `zerith secret list` funciona no backend de arquivo (zerith secret backend)"
                .into());
        }
        // Só nomes: o valor nunca sai daqui.
        let names = store
            .list()
            .map_err(|e| format!("{e} (zerith secret backend mostra o backend ativo)"))?;
        return Ok(names.iter().map(|n| format!("{n}\n")).collect());
    }
    if sub == Some("backend") {
        let mut out = format!("{}  ({})\n", store.label(), choice.reason);
        if let Backend::File(f) = store {
            out += &format!("pasta: {}\n", f.dir.display());
            if let Some(c) = &f.creds {
                out += &format!("credenciais do systemd: {}\n", c.display());
            }
        }
        return Ok(out);
    }
    let name = pos.get(2).ok_or("secret needs a name")?;
    Ok(match sub {
        Some("set") => {
            let value = match pos.get(3) {
                Some(v) => v.to_string(),
                // Tudo, até o fim da entrada: chaves PEM, JSON de conta.
                None if multiline => {
                    let mut all = String::new();
                    stdin.read_to_string(&mut all)?;
                    all.trim_end_matches(['\r', '\n']).to_string()
                }
                None => {
                    let mut line = String::new();
                    stdin.read_line(&mut line)?;
                    line.trim_end_matches(['\r', '\n']).to_string()
                }
            };
            if value.is_empty() {
                return Err("valor vazio; nada gravado".into());
            }
            secrets::validate_secret_value(name, &value)?;
            store.set(name, &value)?;
            format!(
                "{name} gravado {where_} ({} caracteres, {})\n",
                value.chars().count(),
                secrets::mask(&value)
            )
        }
        Some("get") => format!("{name} {}\n", secrets::mask(&store.get(name)?)),
        Some("delete") => {
            store.delete(name)?;
            format!("{name} removido\n")
        }
        _ => {
            return Err(
                "usage: zerith secret set <name> [value] [--multiline] | get|delete <name> | list | backend"
                    .into(),
            )
        }
    })
}

/// `[s]im / [n]ão / [t]odos nesta conversa` (and `[p]rojeto` when the runtime
/// offers a rule to save) on stderr; anything else is no.
/// The turn waits here, on its own thread, which is what the gate expects.
fn ask_terminal(tool: &str, summary: &str, always: Option<&str>) -> zerith_runtime::Approval {
    use std::io::Write;
    let mut err = std::io::stderr();
    let _ = write!(
        err,
        "{}",
        ui::render_approval_box(ui::ColorMode::detect(), tool, summary, always)
    );
    let _ = err.flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return zerith_runtime::Approval::Deny;
    }
    parse_answer(&line)
}

fn parse_answer(line: &str) -> zerith_runtime::Approval {
    match line.trim().to_lowercase().as_str() {
        "s" | "sim" | "y" | "yes" => zerith_runtime::Approval::AllowOnce,
        "t" | "todos" | "a" | "all" => zerith_runtime::Approval::AllowSession,
        "p" | "projeto" => zerith_runtime::Approval::AllowProject,
        _ => zerith_runtime::Approval::Deny,
    }
}

struct CliTurnCtx<'a> {
    settings: &'a Settings,
    store: &'a Store,
    client: &'a Client,
    memory: Option<&'a dyn MemoryBackend>,
    scope: &'a Scope,
    skills: Option<&'a Library>,
    tools: &'a mut Registry,
    policy: &'a mut Policy,
    approver: &'a zerith_runtime::ApprovalSender,
    gate: &'a zerith_runtime::ApprovalGate,
    interactive: bool,
    workspace: &'a std::path::Path,
    spill_dir: std::path::PathBuf,
    cancel: &'a Cancel,
}

fn execute_cli_turn(
    ctx: &mut CliTurnCtx<'_>,
    session_id: &str,
    model: &str,
    prompt: &str,
    reasoning_effort: Option<&str>,
    sink: &mut dyn FnMut(&RunEvent),
) -> Result<TurnReport, Box<dyn std::error::Error>> {
    let guards = Guards::new(ctx.settings.clone(), ctx.policy, session_id.to_string());
    ctx.tools.register(guards.enter_plan_mode_tool());
    ctx.tools.register(guards.exit_plan_mode_tool());
    let opts = AgentOptions {
        tools: Some(ctx.tools),
        policy: Some(ctx.policy),
        approvals: ctx.interactive.then_some(ctx.gate),
        middleware: vec![Box::new(guards)],
        spill_dir: Some(ctx.spill_dir.clone()),
        reasoning_effort: reasoning_effort.map(str::to_string),
        ..AgentOptions::for_profile(zerith_runtime::active_profile())
    };
    match zerith_runtime::compact::auto_compact_routed(
        ctx.store,
        ctx.settings,
        ctx.client,
        session_id,
        model,
        opts.history,
        ctx.cancel,
    ) {
        Ok(Some(r)) => eprintln!(
            "zerith: histórico resumido ({} → {} tokens)",
            r.tokens_before, r.tokens_after
        ),
        Ok(None) => {}
        Err(e) => eprintln!("zerith: resumo automático falhou: {e}"),
    }

    let color = ui::ColorMode::detect();
    let started = std::time::Instant::now();
    let mut tool_count = 0usize;
    let mut had_work = false;
    let mut wrote_prose_sep = false;
    let mut streamed = false;
    let mut md = ui::MarkdownStream::new(color);
    let mut digest = zerith_runtime::learn::TurnDigest::new(prompt);
    let result = run_agent_turn(
        ctx.store,
        ctx.client,
        TurnContext {
            memory: ctx.memory,
            scope: Some(ctx.scope),
            skills: ctx.skills,
            settings: Some(ctx.settings),
            project_dir: Some(ctx.workspace),
            ..TurnContext::default()
        },
        opts,
        session_id,
        model,
        prompt,
        ctx.cancel,
        |e| {
            digest.observe(&e);
            sink(&e);
            match e {
                RunEvent::Delta(text) => {
                    if had_work && !wrote_prose_sep {
                        println!();
                        wrote_prose_sep = true;
                    }
                    streamed = true;
                    let rendered = md.push(&text);
                    if !rendered.is_empty() {
                        print!("{rendered}");
                        let _ = std::io::Write::flush(&mut std::io::stdout());
                    }
                }
                RunEvent::Reasoning(r) => {
                    let line = ui::render_reasoning(color, &r);
                    if !line.is_empty() {
                        had_work = true;
                        eprintln!("{line}");
                    }
                }
                RunEvent::ApprovalNeeded {
                    id,
                    tool,
                    summary,
                    always,
                } => {
                    ctx.approver
                        .answer(id, ask_terminal(&tool, &summary, always.as_deref()));
                }
                RunEvent::Notice { text } => {
                    had_work = true;
                    eprintln!("{}", ui::render_notice(color, &text));
                }
                RunEvent::ToolCall { name, args, .. } => {
                    had_work = true;
                    tool_count += 1;
                    eprintln!("{}", ui::render_tool_call(color, &name, &args));
                }
                RunEvent::ToolResult {
                    name,
                    ok,
                    output_preview,
                    ..
                } => {
                    had_work = true;
                    eprintln!(
                        "{}",
                        ui::render_tool_result(color, &name, ok, &output_preview)
                    );
                }
                RunEvent::Steered { text } => {
                    had_work = true;
                    eprintln!("{}", ui::render_steered(color, &text));
                }
                RunEvent::SkillsLoaded { names } => {
                    let line = ui::render_skills_loaded(color, &names);
                    if !line.is_empty() {
                        had_work = true;
                        eprintln!("{line}");
                    }
                }
                RunEvent::Route {
                    account_id,
                    provider,
                    model,
                    attempts,
                } if attempts > 1 => {
                    had_work = true;
                    eprintln!(
                        "{}",
                        ui::render_failover(color, attempts, &account_id, &provider, &model)
                    );
                }
                _ => {}
            }
        },
    );

    if let Ok(r) = &result {
        digest.answer = r.text.clone();
        headless::learn_after(
            ctx.settings,
            ctx.store,
            ctx.client,
            session_id,
            model,
            ctx.memory.map(|m| (m, ctx.scope)),
            ctx.skills,
            &digest,
            ctx.cancel,
        );
    }

    let report = match result {
        Ok(r) => r,
        Err(RunError::Provider(ProviderError::Cancelled)) => {
            return Err(Box::new(ExitWith(
                signals::received().unwrap_or(143),
                "cancelado".into(),
            )))
        }
        Err(e) => return Err(e.into()),
    };
    if streamed {
        let tail = md.finish();
        if !tail.is_empty() {
            print!("{tail}");
        }
        println!();
    } else {
        if had_work && !report.text.is_empty() {
            println!();
        }
        let mut rendered = md.push(&report.text);
        rendered.push_str(&md.finish());
        println!("{rendered}");
    }
    if color == ui::ColorMode::TrueColor {
        eprintln!(
            "{}",
            ui::render_turn_footer(
                color,
                &report,
                model,
                started.elapsed().as_millis(),
                tool_count
            )
        );
    } else {
        eprintln!("{}", format_chat_footer(&report, model));
    }
    Ok(report)
}

/// One turn: resolve the session, stream the answer, persist it whole.
fn chat(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let args::ChatArgs {
        prompt,
        session: session_flag,
        model: model_flag,
        remote: remote_flag,
    } = parse_chat(args)?;

    let mut settings = load_settings(paths);
    let contrib = zerith_plugins::Library::open(&paths.root().join("plugins"))
        .and_then(|l| l.contributions())
        .ok();
    if let Some(c) = &contrib {
        c.apply_hooks(&mut settings);
    }
    zerith_runtime::bili::attach(paths.root(), settings.context.billion_context);
    zerith_providers::models::warm_catalog(paths.root().join("cache"));
    let cfg = provider_config(&settings)?;
    let model = resolve_model(model_flag, &settings, &cfg)
        .ok_or("sem modelo: use --model, routing.main_model ou ZERITH_MODEL")?;
    let client = Client::new(cfg)?;

    paths.ensure()?;
    let store = Store::open(paths.db())?;
    let session_id = select_session(&store, &session_flag, &prompt)?;

    let workspace = std::env::current_dir().unwrap_or_else(|_| paths.root().to_path_buf());
    let mut policy = Policy::from_settings(&settings, &workspace)?;
    let mut tools = Registry::new();
    let remote_label = if let Some(raw) = remote_flag.as_deref() {
        let target = zerith_tools::remote::parse_remote_target(raw, &settings.remote.targets)?;
        tools.register(zerith_tools::remote::remote_shell_tool(
            target,
            raw.to_string(),
        ));
        Some(raw.to_string())
    } else {
        None
    };
    let mut mcp = zerith_mcp::McpRegistry::load(paths, Some(&workspace));
    if let Some(c) = &contrib {
        mcp.extend(c.mcp.iter().map(|(_, s)| s.clone()).collect());
    }
    for note in &mcp.notes {
        eprintln!("zerith: {note}");
    }
    let done = mcp.register_into(&mut tools);
    for e in &done.errors {
        eprintln!("zerith: {e}");
    }
    let expanded = if mcp.is_empty() {
        prompt
    } else {
        let (text, errors) = mcp.expand_mentions(&prompt);
        for e in &errors {
            eprintln!("zerith: {e}");
        }
        text
    };
    let prompt = match remote_label {
        Some(raw) => format!(
            "[alvo remoto ativo: {raw} — use a ferramenta remote_shell para executar comandos nesse host/container]\n\n{expanded}"
        ),
        None => expanded,
    };
    let have: Vec<String> = tools.specs().iter().map(|s| s.name.clone()).collect();
    for t in zerith_tools::authoring_tools(zerith_tools::Authoring {
        paths: paths.clone(),
        project_dir: Some(workspace.clone()),
        tools: have,
        mode: policy.mode().settings_name().to_string(),
    }) {
        tools.register(t);
    }

    let memory = SqliteMemory::open(paths.db())?;
    let scope = Scope::workspace(&workspace);
    let memory = (!settings.memory.paused).then_some(&memory as &dyn MemoryBackend);
    let skills = Library::open(paths.skills()).ok().map(|l| {
        if let Some(c) = &contrib {
            l.with_extra(c.skill_dirs())
        } else {
            l
        }
    });

    let cancel = Cancel::default();
    signals::install(cancel.clone());
    let (approver, gate) = zerith_runtime::approval_channel();
    let interactive = std::io::IsTerminal::is_terminal(&std::io::stdin());

    let mut ctx = CliTurnCtx {
        settings: &settings,
        store: &store,
        client: &client,
        memory,
        scope: &scope,
        skills: skills.as_ref(),
        tools: &mut tools,
        policy: &mut policy,
        approver: &approver,
        gate: &gate,
        interactive,
        workspace: &workspace,
        spill_dir: paths.root().join("spill"),
        cancel: &cancel,
    };
    let res = execute_cli_turn(&mut ctx, &session_id, &model, &prompt, None, &mut |_| {});

    let end = zerith_core::hooks::run_hooks(
        zerith_core::hooks::HookEvent::SessionEnd,
        &zerith_core::hooks::HookPayload {
            session_id,
            cwd: workspace,
            ..Default::default()
        },
        &settings,
    );
    for e in &end.errors {
        eprintln!("zerith: {e}");
    }

    res?;
    Ok(())
}

#[derive(Debug, PartialEq)]
enum ReplSlash<'a> {
    Help,
    Exit,
    Clear,
    Compact,
    Sessions(Option<&'a str>),
    Model(Option<&'a str>),
    Mode(Option<&'a str>),
    Effort(Option<&'a str>),
    Rewind(Option<i64>),
    Goal(Option<&'a str>),
    Btw(Option<&'a str>),
    Review(Option<&'a str>),
    Unknown(&'a str),
}

fn parse_repl_slash(line: &str) -> Option<ReplSlash<'_>> {
    let trimmed = line.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let rest = parts.next().map(str::trim).filter(|s| !s.is_empty());
    Some(match cmd {
        "/help" | "/?" => ReplSlash::Help,
        "/exit" | "/quit" => ReplSlash::Exit,
        "/clear" | "/new" => ReplSlash::Clear,
        "/compact" => ReplSlash::Compact,
        "/sessions" => ReplSlash::Sessions(rest),
        "/model" => ReplSlash::Model(rest),
        "/mode" => ReplSlash::Mode(rest),
        "/effort" => ReplSlash::Effort(rest),
        "/rewind" => ReplSlash::Rewind(rest.and_then(|s| s.parse().ok())),
        "/goal" => ReplSlash::Goal(rest),
        "/btw" => ReplSlash::Btw(rest),
        "/review" => ReplSlash::Review(rest),
        other => ReplSlash::Unknown(other),
    })
}

/// Interactive multi-turn terminal REPL keeping store, warm HTTP client,
/// MCP servers, policy handle, and session grants loaded across turns.
fn repl(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead, Write};
    let parsed = parse_repl(args)?;

    let mut settings = load_settings(paths);
    let contrib = zerith_plugins::Library::open(&paths.root().join("plugins"))
        .and_then(|l| l.contributions())
        .ok();
    if let Some(c) = &contrib {
        c.apply_hooks(&mut settings);
    }
    zerith_runtime::bili::attach(paths.root(), settings.context.billion_context);
    zerith_providers::models::warm_catalog(paths.root().join("cache"));
    let cfg = provider_config(&settings)?;
    let mut model = resolve_model(parsed.model, &settings, &cfg)
        .ok_or("sem modelo: use --model, routing.main_model ou ZERITH_MODEL")?;
    let client = Client::new(cfg)?;

    paths.ensure()?;
    let store = Store::open(paths.db())?;
    let workspace = parsed
        .workspace
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| paths.root().to_path_buf()));
    let base_policy = Policy::from_settings(&settings, &workspace)?;
    let mode_handle =
        zerith_security::ModeHandle::new(parsed.mode.unwrap_or_else(|| base_policy.mode()));
    let mut policy = base_policy.with_handle(mode_handle.clone());

    let mut tools = Registry::new();
    let remote_label = if let Some(raw) = parsed.remote.as_deref() {
        let target = zerith_tools::remote::parse_remote_target(raw, &settings.remote.targets)?;
        tools.register(zerith_tools::remote::remote_shell_tool(
            target,
            raw.to_string(),
        ));
        Some(raw.to_string())
    } else {
        None
    };
    let mut mcp = zerith_mcp::McpRegistry::load(paths, Some(&workspace));
    if let Some(c) = &contrib {
        mcp.extend(c.mcp.iter().map(|(_, s)| s.clone()).collect());
    }
    for note in &mcp.notes {
        eprintln!("zerith: {note}");
    }
    let done = mcp.register_into(&mut tools);
    for e in &done.errors {
        eprintln!("zerith: {e}");
    }
    let have: Vec<String> = tools.specs().iter().map(|s| s.name.clone()).collect();
    for t in zerith_tools::authoring_tools(zerith_tools::Authoring {
        paths: paths.clone(),
        project_dir: Some(workspace.clone()),
        tools: have,
        mode: policy.mode().settings_name().to_string(),
    }) {
        tools.register(t);
    }

    let memory = SqliteMemory::open(paths.db())?;
    let scope = Scope::workspace(&workspace);
    let memory = (!settings.memory.paused).then_some(&memory as &dyn MemoryBackend);
    let skills = Library::open(paths.skills()).ok().map(|l| {
        if let Some(c) = &contrib {
            l.with_extra(c.skill_dirs())
        } else {
            l
        }
    });

    let grants: zerith_runtime::SharedGrants = Default::default();
    let (approver, gate) = zerith_runtime::approval_channel_with_grants(grants.clone());
    let interactive = std::io::IsTerminal::is_terminal(&std::io::stdin());

    let mut session_id: Option<String> = if !matches!(parsed.session.target, Target::New) {
        Some(select_session(&store, &parsed.session, "REPL")?)
    } else {
        None
    };
    let mut effort: Option<String> = parsed.effort;
    let mut announced_remote = false;
    let stdin = std::io::stdin();
    let mut reader = std::io::BufReader::new(stdin.lock());
    signals::install_repl();

    let color = ui::ColorMode::detect();
    let ws_name = workspace
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| workspace.display().to_string());
    eprintln!(
        "{}",
        ui::render_repl_banner(
            color,
            zerith_core::VERSION,
            &ws_name,
            &model,
            mode_handle.get().settings_name(),
            settings.memory.paused,
            effort.as_deref(),
            remote_label.as_deref(),
        )
    );
    if let Some(raw) = &remote_label {
        eprintln!(
            "{}",
            ui::render_status(
                color,
                "✦",
                ui::StatusKind::Info,
                &format!("alvo remoto ativo `{raw}` (ferramenta remote_shell habilitada)")
            )
        );
    }

    loop {
        let sid_tag = session_id
            .as_deref()
            .map(|s| s.chars().take(8).collect::<String>())
            .unwrap_or_else(|| "nova".into());
        eprint!(
            "{}",
            ui::render_repl_prompt(
                color,
                &ws_name,
                &sid_tag,
                mode_handle.get().settings_name(),
                &model,
            )
        );
        let _ = std::io::stderr().flush();

        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut goal: Option<String> = None;
        if let Some(cmd) = parse_repl_slash(trimmed) {
            match cmd {
                ReplSlash::Help => eprintln!("{}", ui::render_repl_help(color)),
                ReplSlash::Exit => break,
                ReplSlash::Clear => {
                    session_id = None;
                    announced_remote = false;
                    if let Ok(mut g) = grants.lock() {
                        g.clear();
                    }
                    eprintln!(
                        "{}",
                        ui::render_status(
                            color,
                            "✓",
                            ui::StatusKind::Ok,
                            "próxima mensagem iniciará nova sessão (grants limpos)."
                        )
                    );
                }
                ReplSlash::Model(Some(m)) => {
                    model = m.to_string();
                    eprintln!(
                        "{}",
                        ui::render_status(
                            color,
                            "✓",
                            ui::StatusKind::Ok,
                            &format!("modelo → {model}")
                        )
                    );
                }
                ReplSlash::Model(None) => eprintln!(
                    "{}",
                    ui::render_status(
                        color,
                        "·",
                        ui::StatusKind::Info,
                        &format!("modelo atual → {model}")
                    )
                ),
                ReplSlash::Mode(Some(m)) => match zerith_security::Mode::parse(m) {
                    Some(parsed_mode) => {
                        mode_handle.set(parsed_mode);
                        eprintln!(
                            "{}",
                            ui::render_status(
                                color,
                                "✓",
                                ui::StatusKind::Ok,
                                &format!("modo → {}", parsed_mode.settings_name())
                            )
                        );
                    }
                    None => eprintln!(
                        "{}",
                        ui::render_status(
                            color,
                            "✗",
                            ui::StatusKind::Err,
                            &format!(
                                "modo inválido `{m}` (use default, acceptEdits, plan ou bypass)"
                            )
                        )
                    ),
                },
                ReplSlash::Mode(None) => {
                    eprintln!(
                        "{}",
                        ui::render_status(
                            color,
                            "·",
                            ui::StatusKind::Info,
                            &format!("modo atual → {}", mode_handle.get().settings_name())
                        )
                    )
                }
                ReplSlash::Effort(Some(e)) => {
                    let norm = e.to_ascii_lowercase();
                    if norm == "off" {
                        effort = None;
                        eprintln!(
                            "{}",
                            ui::render_status(color, "✓", ui::StatusKind::Ok, "effort → off")
                        );
                    } else if matches!(norm.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                        effort = Some(norm.clone());
                        eprintln!(
                            "{}",
                            ui::render_status(
                                color,
                                "✓",
                                ui::StatusKind::Ok,
                                &format!("effort → {norm}")
                            )
                        );
                    } else {
                        eprintln!(
                            "{}",
                            ui::render_status(
                                color,
                                "✗",
                                ui::StatusKind::Err,
                                &format!("effort inválido `{e}` (use off, low, medium, high, xhigh ou max)")
                            )
                        );
                    }
                }
                ReplSlash::Effort(None) => {
                    eprintln!(
                        "{}",
                        ui::render_status(
                            color,
                            "·",
                            ui::StatusKind::Info,
                            &format!("effort atual → {}", effort.as_deref().unwrap_or("off"))
                        )
                    )
                }
                ReplSlash::Compact => {
                    let Some(sid) = session_id.as_deref() else {
                        eprintln!("zerith: nenhuma sessão ativa para compactar.");
                        continue;
                    };
                    let cancel = Cancel::default();
                    let _turn_sig = signals::arm_turn(cancel.clone());
                    match zerith_runtime::compact::compact_now(
                        &store, &client, sid, &model, &cancel, None,
                    ) {
                        Ok(Some(r)) => eprintln!(
                            "zerith: compactado ({} -> {} tokens)",
                            r.tokens_before, r.tokens_after
                        ),
                        Ok(None) => eprintln!("zerith: nada para compactar."),
                        Err(_) if cancel.is_cancelled() => eprintln!(
                            "{}",
                            ui::render_status(
                                color,
                                "!",
                                ui::StatusKind::Warn,
                                "compactação cancelada (Ctrl+C)"
                            )
                        ),
                        Err(e) => eprintln!("zerith: falha ao compactar: {e}"),
                    }
                }
                ReplSlash::Rewind(turn) => {
                    let Some(sid) = session_id.as_deref() else {
                        eprintln!("zerith: nenhuma sessão ativa.");
                        continue;
                    };
                    match turn {
                        Some(t) => match zerith_sessions::checkpoints::restore_turn(
                            &store,
                            paths.root(),
                            sid,
                            t,
                        ) {
                            Ok(rep) => eprintln!(
                                "zerith: restaurado turno {t} (arquivos restaurados={}, removidos={}, msgs={})",
                                rep.files_restored, rep.files_removed, rep.messages_archived
                            ),
                            Err(e) => eprintln!("zerith: rewind falhou: {e}"),
                        },
                        None => match zerith_sessions::checkpoints::list(&store, paths.root(), sid)
                        {
                            Ok(cps) if cps.is_empty() => eprintln!("zerith: sem checkpoints nesta sessão."),
                            Ok(cps) => {
                                for cp in cps {
                                    eprintln!("  turno {} ({} arquivos)", cp.turn, cp.files);
                                }
                                eprintln!("use /rewind <turno> para restaurar.");
                            }
                            Err(e) => eprintln!("zerith: erro ao listar checkpoints: {e}"),
                        },
                    }
                }
                ReplSlash::Sessions(None) => match store.list_sessions(15) {
                    Ok(rows) => {
                        for s in rows {
                            eprintln!(
                                "  {}  {}",
                                s.id.chars().take(8).collect::<String>(),
                                s.title
                            );
                        }
                    }
                    Err(e) => eprintln!("zerith: {e}"),
                },
                ReplSlash::Sessions(Some(key)) => match store.resolve_session(key) {
                    Ok(s) => {
                        session_id = Some(s.id.clone());
                        eprintln!("zerith: sessão ativa -> {} ({})", s.id, s.title);
                    }
                    Err(e) => eprintln!("zerith: {e}"),
                },
                ReplSlash::Goal(None) => eprintln!("zerith: uso: /goal <objetivo>"),
                ReplSlash::Goal(Some(objective)) => goal = Some(objective.to_string()),
                ReplSlash::Btw(None) => eprintln!("zerith: uso: /btw <pergunta>"),
                ReplSlash::Btw(Some(question)) => {
                    let Some(sid) = session_id.as_deref() else {
                        eprintln!("zerith: /btw precisa de uma conversa ativa.");
                        continue;
                    };
                    // Nada vai para o histórico: a resposta só aparece aqui.
                    match zerith_runtime::btw::ask(
                        &store,
                        &client,
                        TurnContext {
                            skills: skills.as_ref(),
                            settings: Some(&settings),
                            project_dir: Some(&workspace),
                            ..TurnContext::default()
                        },
                        Some(&tools),
                        zerith_runtime::active_profile().limits().history_window,
                        sid,
                        &model,
                        question,
                        &Cancel::default(),
                    ) {
                        Ok(a) => println!("\n[pergunta paralela] {}\n", a.text),
                        Err(e) => eprintln!("zerith: /btw falhou: {}", redact(&e.to_string())),
                    }
                }
                ReplSlash::Review(focus) => {
                    let Some(sid) = session_id.as_deref() else {
                        eprintln!("zerith: /review precisa de uma conversa ativa.");
                        continue;
                    };
                    let cancel = Cancel::default();
                    let _turn_sig = signals::arm_turn(cancel.clone());
                    match zerith_runtime::review::run(
                        &store,
                        &client,
                        TurnContext {
                            settings: Some(&settings),
                            project_dir: Some(&workspace),
                            ..TurnContext::default()
                        },
                        sid,
                        &model,
                        focus.unwrap_or(""),
                        &cancel,
                    ) {
                        Ok(a) => println!("\n[revisão · {}]\n{}\n", a.model, a.text),
                        Err(_) if cancel.is_cancelled() => eprintln!(
                            "{}",
                            ui::render_status(
                                color,
                                "!",
                                ui::StatusKind::Warn,
                                "revisão cancelada (Ctrl+C)"
                            )
                        ),
                        Err(e) => eprintln!("zerith: /review falhou: {}", redact(&e.to_string())),
                    }
                }
                ReplSlash::Unknown(other) => {
                    eprintln!(
                        "{}",
                        ui::render_status(
                            color,
                            "!",
                            ui::StatusKind::Warn,
                            &format!("comando desconhecido {other} (tente /help)")
                        )
                    );
                }
            }
            if goal.is_none() {
                continue;
            }
        }

        let sid = match &session_id {
            Some(s) => s.clone(),
            None => {
                let title = goal.as_deref().unwrap_or(trimmed);
                let s = select_session(&store, &SessionArgs::default(), title)?;
                let _ = store.set_workspace(&s, &workspace.to_string_lossy());
                session_id = Some(s.clone());
                s
            }
        };
        let typed = goal.as_deref().unwrap_or(trimmed);
        let expanded = if mcp.is_empty() {
            typed.to_string()
        } else {
            let (text, errors) = mcp.expand_mentions(typed);
            for e in &errors {
                eprintln!("zerith: {e}");
            }
            text
        };
        let prompt = match remote_label.as_deref() {
            Some(raw) if !announced_remote => {
                announced_remote = true;
                format!(
                    "[alvo remoto ativo: {raw} — use a ferramenta remote_shell para executar comandos nesse host/container]\n\n{expanded}"
                )
            }
            _ => expanded,
        };

        let cancel = Cancel::default();
        let _turn_sig = signals::arm_turn(cancel.clone());
        let mut ctx = CliTurnCtx {
            settings: &settings,
            store: &store,
            client: &client,
            memory,
            scope: &scope,
            skills: skills.as_ref(),
            tools: &mut tools,
            policy: &mut policy,
            approver: &approver,
            gate: &gate,
            interactive,
            workspace: &workspace,
            spill_dir: paths.root().join("spill"),
            cancel: &cancel,
        };
        if goal.is_some() {
            let judge = zerith_runtime::goal::ClientJudge::new(Some(&settings), &client, &model);
            eprintln!("zerith: objetivo ativo (juiz: {})", judge.model);
            let out = zerith_runtime::goal::run(
                &prompt,
                &judge,
                &cancel,
                zerith_runtime::goal::MAX_ROUNDS,
                |_, p| {
                    let mut ev = zerith_runtime::goal::Evidence::new(&workspace);
                    execute_cli_turn(&mut ctx, &sid, &model, p, effort.as_deref(), &mut |e| {
                        ev.observe(e)
                    })
                    .map(|r| zerith_runtime::goal::Round {
                        answer: r.text,
                        evidence: ev,
                    })
                    .map_err(|e| redact(&e.to_string()))
                },
                |l| eprintln!("{l}"),
            );
            eprintln!("{}", out.line());
        } else if let Err(e) = execute_cli_turn(
            &mut ctx,
            &sid,
            &model,
            &prompt,
            effort.as_deref(),
            &mut |_| {},
        ) {
            if cancel.is_cancelled() {
                eprintln!(
                    "{}",
                    ui::render_status(color, "!", ui::StatusKind::Warn, "turno cancelado (Ctrl+C)")
                );
            } else {
                eprintln!("zerith: {}", redact(&e.to_string()));
            }
        }
    }

    if let Some(sid) = session_id {
        let end = zerith_core::hooks::run_hooks(
            zerith_core::hooks::HookEvent::SessionEnd,
            &zerith_core::hooks::HookPayload {
                session_id: sid,
                cwd: workspace,
                ..Default::default()
            },
            &settings,
        );
        for e in &end.errors {
            eprintln!("zerith: {e}");
        }
    }
    Ok(())
}

fn format_chat_footer(report: &TurnReport, fallback_model: &str) -> String {
    let acc = report.account_id.as_deref().unwrap_or("-");
    let mdl = report.model_used.as_deref().unwrap_or(fallback_model);
    if report.saved_tokens > 0 {
        format!(
            "\n[turn] {}  conta {}  modelo {}  tokens {}→{}  saved {} (rtk:{})  msg {}",
            report.session_id,
            acc,
            mdl,
            report.prompt_tokens,
            report.completion_tokens,
            report.saved_tokens,
            report.saved_rtk_tokens,
            report.message_id,
        )
    } else {
        format!(
            "\n[turn] {}  conta {}  modelo {}  tokens {}→{}  msg {}",
            report.session_id,
            acc,
            mdl,
            report.prompt_tokens,
            report.completion_tokens,
            report.message_id,
        )
    }
}

fn providers(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let settings = load_settings(paths);
    let cfg = provider_config(&settings)?;
    match args.get(1).map(String::as_str) {
        None | Some("show") => println!("{}", cfg.redacted()),
        Some("probe") => {
            let client = Client::new(cfg)?;
            let probe = client.probe();
            println!(
                "{}  http {}  {} ms  {} models",
                if probe.ok { "ok" } else { "fail" },
                probe.status,
                probe.latency_ms,
                probe.models.len()
            );
            if !probe.detail.is_empty() {
                println!("{}", probe.detail);
            }
        }
        Some("models") => {
            let client = Client::new(cfg)?;
            for id in client.models()? {
                println!("{id}");
            }
        }
        Some("chat") => {
            let model = args
                .get(2)
                .cloned()
                .or_else(|| {
                    settings
                        .routing
                        .main_model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .or_else(|| cfg.default_model.clone())
                .ok_or("providers chat precisa de um modelo (ou ZERITH_MODEL)")?;
            let prompt = args
                .get(3)
                .cloned()
                .ok_or("providers chat precisa de um prompt")?;
            let client = Client::new(cfg)?;
            let req = ChatRequest::new(model, vec![ChatMessage::user(prompt)]);
            let out = client.complete(&req, &Default::default())?;
            if let Some(r) = out.reasoning {
                eprintln!("[reasoning]\n{r}");
            }
            println!("{}", out.text);
        }
        Some(other) => return Err(format!("comando desconhecido: providers {other}").into()),
    }
    Ok(())
}

/// `zerith import claude-code|codex`: plano por tipo, confirmação, relatório.
fn import_external(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use zerith_importers::claude_code::{self as cc, Action, Options};
    let a = parse_import_external(args)?;
    let project = std::env::current_dir().ok();
    let opt = Options {
        sessions: a.sessions,
        config: a.config,
        all_sessions: a.all_sessions,
        visible: a.visible,
        ..Options::default()
    };
    let (name, items) = match args.get(1).map(String::as_str) {
        Some("codex") => {
            let src = zerith_importers::codex::CodexSource::detect(project)
                .ok_or("Codex não encontrado (~/.codex ou CODEX_HOME)")?;
            ("Codex", zerith_importers::codex::plan(&src, paths, &opt))
        }
        _ => {
            let src = cc::ClaudeSource::detect(project)
                .ok_or("Claude Code não encontrado (~/.claude ou CLAUDE_CONFIG_DIR)")?;
            ("Claude Code", cc::plan(&src, paths, &opt))
        }
    };
    println!("Importar do {name} para {}\n", paths.root().display());
    print!("{}", cc::render_plan(&items));
    let todo = items
        .iter()
        .filter(|i| matches!(i.action, Action::Import | Action::Append))
        .count();
    if a.dry_run {
        println!("\n(--dry-run: nada foi gravado)");
        return Ok(());
    }
    if todo == 0 {
        println!("\nNada a importar.");
        return Ok(());
    }
    if !a.yes {
        eprint!("\nAplicar {todo} itens? [s/N] ");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(
            line.trim().to_lowercase().as_str(),
            "s" | "sim" | "y" | "yes"
        ) {
            println!("Cancelado.");
            return Ok(());
        }
    }
    let report = cc::apply(&items, paths);
    println!("\n{}", report.render());
    Ok(())
}

fn import_hermes(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let a = parse_import_hermes(args)?;
    if a.all {
        return import_hermes_all(paths, &a);
    }
    paths.ensure()?;
    let store = Store::open(paths.db())?;
    let report: ImportReport = match &a.jsonl {
        Some(file) => import_jsonl(
            std::path::Path::new(file),
            a.profile.as_deref().unwrap_or("jsonl"),
            &store,
        )?,
        None => {
            let sources = detect();
            let Some(first) = sources.first() else {
                return Err("no Hermes database found (~/.hermes/state.db); \
                            use --jsonl <file> for an export"
                    .into());
            };
            let picked = match &a.profile {
                Some(p) => sources
                    .iter()
                    .find(|s| &s.profile == p)
                    .ok_or_else(|| format!("no Hermes profile named {p}"))?,
                None => first,
            };
            import(&picked.path, &picked.profile, &store)?
        }
    };
    println!(
        "sessions seen {}  imported {}  skipped {}  resumed {}  messages {}  skipped {}  failed {}",
        report.sessions_seen,
        report.sessions_imported,
        report.sessions_skipped,
        report.sessions_resumed,
        report.messages_imported,
        report.messages_skipped,
        report.failed.len()
    );
    for f in &report.failed {
        eprintln!("failed: {f}");
    }
    Ok(())
}

/// `zerith import hermes --all`: mostra o plano (nada gravado), pergunta, e
/// só então aplica com backup. `--dry-run` para no plano; `--yes` não pergunta.
fn import_hermes_all(
    paths: &Paths,
    a: &crate::args::ImportHermes,
) -> Result<(), Box<dyn std::error::Error>> {
    use zerith_importers::hermes_migrate::{run, Options, KINDS};
    let home = match &a.home {
        Some(h) => std::path::PathBuf::from(h),
        None => zerith_importers::hermes_setup::hermes_home().ok_or(
            "Hermes não encontrado (HERMES_HOME, ~/.hermes, %LOCALAPPDATA%\\hermes); use --home",
        )?,
    };
    if let Some(only) = &a.only {
        if let Some(bad) = only.iter().find(|k| !KINDS.contains(&k.as_str())) {
            return Err(format!("tipo desconhecido: {bad} (tipos: {})", KINDS.join(",")).into());
        }
    }
    let mut opts = Options {
        dry_run: true,
        overwrite: a.overwrite,
        migrate_secrets: a.migrate_secrets,
        profile: a.profile.clone(),
        only_pinned_visible: a.only_pinned_visible,
        rebrand: !a.no_rebrand,
        customized_skills: a.customized_skills,
        kinds: a.only.as_ref().map(|k| k.iter().cloned().collect()),
        // As credenciais às vezes ficam em ~/.hermes/creds mesmo com o home
        // do Hermes em %LOCALAPPDATA%.
        extra_creds: vec![home_dir().join(".hermes").join("creds")],
    };
    let vault = zerith_core::secrets::Configured;
    let plan = run(&home, paths, &opts, &vault)?;
    print!("{}", plan.markdown());
    let pending = plan
        .items
        .iter()
        .any(|i| i.status != zerith_importers::plan::Status::Skipped);
    if a.dry_run {
        println!(
            "
(plano apenas: nada foi gravado)"
        );
        return Ok(());
    }
    if !pending {
        println!(
            "
Nada a migrar."
        );
        return Ok(());
    }
    if !a.yes {
        print!(
            "
Aplicar a migração? Um backup é feito antes. [s/N] "
        );
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut ans = String::new();
        std::io::stdin().read_line(&mut ans)?;
        if !matches!(
            ans.trim().to_lowercase().as_str(),
            "s" | "sim" | "y" | "yes"
        ) {
            println!("Nada foi gravado.");
            return Ok(());
        }
    }
    opts.dry_run = false;
    let done = run(&home, paths, &opts, &vault)?;
    let errors = done
        .items
        .iter()
        .filter(|i| i.status == zerith_importers::plan::Status::Error)
        .count();
    println!(
        "
Migração aplicada{}. Relatório: {}
Backup: {}",
        if errors > 0 {
            format!(" com {errors} erro(s)")
        } else {
            String::new()
        },
        done.report_dir.as_deref().unwrap_or("-"),
        done.backup_dir.as_deref().unwrap_or("-")
    );
    Ok(())
}

fn flag_usize(args: &[String], name: &str) -> Option<usize> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1)?.parse().ok()
}

/// Reads `SKILL.md` files. Nothing here runs a skill: `validate` reports facts
/// and exits, which is exactly what an install decision needs.
fn skills(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let sub = args.get(1).map(String::as_str).unwrap_or("list");
    match sub {
        "list" => {
            paths.ensure()?;
            let found = discover(&paths.skills())?;
            if found.is_empty() {
                println!("(no skills in {})", paths.skills().display());
            }
            // What the model sees: enabled user skills and those of enabled plugins.
            let lib = zerith_skills::Library::open(paths.skills())?
                .with_plugins(&paths.root().join("plugins"));
            let on: Vec<_> = lib.enabled().unwrap_or_default();
            for s in found {
                let state = if on.iter().any(|e| e.name == s.frontmatter.name) {
                    "ativa"
                } else {
                    "desativada"
                };
                println!(
                    "{}  {state}  scripts:{}  findings:{}",
                    s.frontmatter.name,
                    s.scripts.len(),
                    s.findings.len()
                );
            }
            for s in on.iter().filter(|s| s.source.starts_with("plugin:")) {
                println!("{}  ativa (plugin)", s.name);
            }
        }
        "validate" | "show" => {
            let dir = args.get(2).ok_or("skills validate needs a directory")?;
            let s = scan(std::path::Path::new(dir))?;
            println!("name          {}", s.frontmatter.name);
            println!("description   {}", s.frontmatter.description);
            if let Some(l) = &s.frontmatter.license {
                println!("license       {l}");
            }
            if let Some(c) = &s.frontmatter.compatibility {
                println!("compatibility {c}");
            }
            for (ext, n) in &s.inventory {
                println!("file          {n} x {ext}");
            }
            for script in &s.scripts {
                println!("script        {script}  (not executed)");
            }
            for f in &s.findings {
                println!("finding       {}  {}", f.severity.as_str(), f.message);
            }
        }
        "install" => {
            let dir = args.get(2).ok_or("skills install needs a directory")?;
            paths.ensure()?;
            let lib = Library::open(paths.skills())?;
            let row = lib.install(std::path::Path::new(dir), dir)?;
            println!("installed {} ({})", row.name, row.status.as_str());
        }
        "remove" => {
            let name = args.get(2).ok_or("skills remove needs a name")?;
            paths.ensure()?;
            Library::open(paths.skills())?.remove(name)?;
            println!("removed {name}");
        }
        "enable" | "disable" => {
            let name = args.get(2).ok_or("skills enable/disable needs a name")?;
            paths.ensure()?;
            let status = if sub == "enable" {
                Status::Enabled
            } else {
                Status::Disabled
            };
            Library::open(paths.skills())?.set_status(name, status)?;
            println!("{name} {}", status.as_str());
        }
        "update" => {
            let (name, from) = args::parse_skills_update(args)?;
            paths.ensure()?;
            let lib = Library::open(paths.skills())?;
            let from = match from {
                Some(f) => f,
                // Without a directory, re-read where it was installed from.
                None => lib
                    .manifest()?
                    .skills
                    .into_iter()
                    .find(|r| r.name == name)
                    .map(|r| r.source)
                    .ok_or_else(|| format!("skill {name} não está instalada"))?,
            };
            if !std::path::Path::new(&from).is_dir() {
                return Err(format!(
                    "{from} não é uma pasta; informe de onde atualizar: skills update {name} <pasta>"
                )
                .into());
            }
            let fresh = lib.update(&name, std::path::Path::new(&from))?;
            println!(
                "updated {name} from {from} to {} file(s)",
                fresh.inventory.values().sum::<usize>()
            );
            for f in &fresh.findings {
                println!("finding       {}  {}", f.severity.as_str(), f.message);
            }
        }
        "rollback" => {
            let name = args.get(2).ok_or("skills rollback needs a name")?;
            paths.ensure()?;
            Library::open(paths.skills())?.rollback(name)?;
            println!("rolled back {name}");
        }
        "merge" => {
            // The same joining that runs after an answer, for all groups now.
            paths.ensure()?;
            let lib = Library::open(paths.skills())?;
            let settings = zerith_core::Settings::load(paths, None).settings;
            let (client, model) = zerith_runtime::learn::consolidation_route(&settings, None)
                .ok_or("nenhum modelo configurado para juntar skills")?;
            let reviewer = zerith_runtime::learn::ClientReviewer {
                client: &client,
                model: &model,
                record: None,
            };
            let cancel = zerith_providers::Cancel::default();
            let mut any = false;
            while let Some(j) =
                zerith_runtime::learn::join_next(&lib, &reviewer, "skills-merge", true, &cancel)?
            {
                any = true;
                match j.skill {
                    Ok(m) => println!(
                        "{} -> {} ({} trecho(s) devolvidos)",
                        j.sources.join(" + "),
                        m.name,
                        m.put_back
                    ),
                    Err(why) => println!("{}: separadas ({why})", j.sources.join(" + ")),
                }
            }
            if !any {
                println!("nenhuma skill da IA repetida");
            }
        }
        "installed" => {
            paths.ensure()?;
            let lib = Library::open(paths.skills())?;
            let rows = lib.manifest()?.skills;
            if rows.is_empty() {
                println!("(nothing installed)");
            }
            for r in rows {
                println!(
                    "{}  {:<9} {}  {}",
                    r.name,
                    r.status.as_str(),
                    r.license,
                    r.source
                );
            }
        }
        "catalog" => {
            paths.ensure()?;
            let force = args.iter().any(|a| a == "--refresh");
            let token = std::env::var("GITHUB_TOKEN").ok();
            let cat = catalog::load(paths.root(), token.as_deref(), force)?;
            println!("fetched_at    {}", cat.fetched_at);
            for e in cat.entries {
                println!(
                    "{:<38} {:>7} stars  {:<12} {}  {}",
                    e.repo, e.stars, e.license, e.updated_at, e.description
                );
            }
        }
        other => return Err(format!("unknown skills command: {other}").into()),
    }
    Ok(())
}

fn remote_cmd(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    match args.get(1).map(String::as_str) {
        Some("list") | None => {
            let settings = load_settings(paths);
            if settings.remote.targets.is_empty() {
                println!("(nenhum alvo remoto configurado em [remote.targets])");
                return Ok(());
            }
            for (alias, uri) in &settings.remote.targets {
                println!("{alias}\t{uri}");
            }
            Ok(())
        }
        Some("add") => {
            let alias = args
                .get(2)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .ok_or("uso: zerith remote add <alias> <ssh://...|docker://...>")?;
            let uri = args
                .get(3)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .ok_or("uso: zerith remote add <alias> <ssh://...|docker://...>")?;
            if alias.starts_with('-')
                || alias.contains('/')
                || alias.chars().any(char::is_whitespace)
            {
                return Err(format!("alias inválido: {alias}").into());
            }
            let empty = std::collections::BTreeMap::new();
            let _ = zerith_tools::remote::parse_remote_target(uri, &empty)?;
            Settings::save_user(paths, |s| {
                s.remote.targets.insert(alias.to_string(), uri.to_string());
            })?;
            println!("Alvo remoto `{alias}` salvo -> {uri}");
            Ok(())
        }
        Some("remove") | Some("rm") => {
            let alias = args.get(2).ok_or("uso: zerith remote remove <alias>")?;
            let mut removed = false;
            Settings::save_user(paths, |s| {
                removed = s.remote.targets.remove(alias).is_some();
            })?;
            if removed {
                println!("Alvo remoto removido: {alias}");
                Ok(())
            } else {
                Err(format!("alvo remoto não encontrado: {alias}").into())
            }
        }
        Some("exec") => {
            let target_arg = args
                .get(2)
                .ok_or("uso: zerith remote exec <alvo> [--] <comando...>")?;
            let rest = args.get(3..).unwrap_or(&[]);
            let cmd_parts = if rest.first().map(String::as_str) == Some("--") {
                &rest[1..]
            } else {
                rest
            };
            if cmd_parts.is_empty() {
                return Err("informe o comando a executar no alvo remoto".into());
            }
            let command = cmd_parts.join(" ");
            let settings = load_settings(paths);
            let target =
                zerith_tools::remote::parse_remote_target(target_arg, &settings.remote.targets)?;
            let (prog, prog_args) = zerith_tools::remote::wrap_remote_command(&target, &command);
            let status = std::process::Command::new(&prog)
                .args(&prog_args)
                .status()?;
            if status.success() {
                Ok(())
            } else {
                let code = status.code().unwrap_or(1) as u8;
                Err(Box::new(ExitWith(
                    code.max(1),
                    format!(
                        "comando remoto encerrou com código {}",
                        status.code().unwrap_or(1)
                    ),
                )))
            }
        }
        Some(other) => Err(format!(
            "subcomando remote desconhecido: {other} (use list|add|remove|exec)"
        )
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn secret_cmd_no_backend_de_arquivo_lista_sem_valores_e_le_multilinha() {
        let root = std::env::temp_dir().join(format!("zerith-secret-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let choice = secrets::choose_with(
            |k| (k == secrets::BACKEND_ENV).then(|| "file".to_string()),
            None,
            &root,
            false,
        );
        let run =
            |args: &[&str], input: &str| secret_cmd_with(&v(args), &choice, &mut input.as_bytes());
        // Sem a flag: só a primeira linha, como antes.
        run(&["secret", "set", "a"], "sk-um\nresto\n").unwrap();
        // Com --multiline: tudo, só a quebra final sai.
        let out = run(&["secret", "set", "--multiline", "pem"], "L1\nL2\n").unwrap();
        assert!(out.contains("backend de arquivo"));
        use secrets::SecretStore;
        assert_eq!(choice.backend.get("a").unwrap(), "sk-um");
        assert_eq!(choice.backend.get("pem").unwrap(), "L1\nL2");
        let list = run(&["secret", "list"], "").unwrap();
        assert_eq!(list, "a\npem\n");
        assert!(!list.contains("sk-") && !list.contains("L1"));
        let b = run(&["secret", "backend"], "").unwrap();
        assert!(
            b.starts_with("file  (ZERITH_SECRETS_BACKEND = file)"),
            "{b}"
        );
        assert!(run(&["secret", "set", "vazio"], "\n").is_err());
        assert!(run(&["secret", "set", "mascarado"], "tmp-fac-[redacted]\n").is_err());
        assert!(
            run(
                &["secret", "set", "label"],
                "[credencial digitada #k3f9q]\n"
            )
            .is_err(),
            "typed placeholder must never enter vault"
        );
        let short = run(&["secret", "set", "curta"], "01973\n").unwrap();
        assert!(short.contains("5 caracteres"), "{short}");
        assert!(choice.backend.get("mascarado").is_err());
        assert!(choice.backend.get("label").is_err());
        run(&["secret", "delete", "a"], "").unwrap();
        let _ = run(&["secret", "delete", "curta"], "");
        assert_eq!(run(&["secret", "list"], "").unwrap(), "pem\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn flag_helpers() {
        let args = v(&["session", "list", "--limit", "7", "--to", "f"]);
        assert_eq!(flag_usize(&args, "--limit"), Some(7));
        assert_eq!(flag_value(&args, "--to").as_deref(), Some("f"));
        assert_eq!(flag_usize(&args, "--missing"), None);
    }

    #[test]
    fn chat_footer_renders_account_model_and_optional_token_savings() {
        let mut report = TurnReport {
            session_id: "s-1".into(),
            message_id: 9,
            text: "ok".into(),
            reasoning: None,
            prompt_tokens: 120,
            completion_tokens: 45,
            saved_rtk_tokens: 30,
            saved_tokens: 30,
            account_id: Some("acct-a".into()),
            model_used: Some("gpt-4o".into()),
            ..Default::default()
        };
        let with_saved = format_chat_footer(&report, "fallback");
        assert_eq!(
            with_saved,
            "\n[turn] s-1  conta acct-a  modelo gpt-4o  tokens 120→45  saved 30 (rtk:30)  msg 9"
        );

        report.saved_tokens = 0;
        report.account_id = None;
        report.model_used = None;
        let without_saved = format_chat_footer(&report, "fallback-m");
        assert_eq!(
            without_saved,
            "\n[turn] s-1  conta -  modelo fallback-m  tokens 120→45  msg 9"
        );
    }

    #[test]
    fn repl_slash_parser_recognizes_all_commands() {
        assert_eq!(parse_repl_slash("/help"), Some(ReplSlash::Help));
        assert_eq!(parse_repl_slash("  /quit "), Some(ReplSlash::Exit));
        assert_eq!(
            parse_repl_slash("/model claude-opus-4"),
            Some(ReplSlash::Model(Some("claude-opus-4")))
        );
        assert_eq!(
            parse_repl_slash("/mode plan"),
            Some(ReplSlash::Mode(Some("plan")))
        );
        assert_eq!(
            parse_repl_slash("/effort high"),
            Some(ReplSlash::Effort(Some("high")))
        );
        assert_eq!(
            parse_repl_slash("/rewind 3"),
            Some(ReplSlash::Rewind(Some(3)))
        );
        assert_eq!(parse_repl_slash("/rewind"), Some(ReplSlash::Rewind(None)));
        assert_eq!(
            parse_repl_slash("/sessions abc"),
            Some(ReplSlash::Sessions(Some("abc")))
        );
        assert_eq!(parse_repl_slash("/compact"), Some(ReplSlash::Compact));
        assert_eq!(
            parse_repl_slash("/goal  A01-A09 passarem "),
            Some(ReplSlash::Goal(Some("A01-A09 passarem")))
        );
        assert_eq!(parse_repl_slash("/goal"), Some(ReplSlash::Goal(None)));
        assert_eq!(
            parse_repl_slash("/btw route-map?"),
            Some(ReplSlash::Btw(Some("route-map?")))
        );
        assert_eq!(parse_repl_slash("/clear"), Some(ReplSlash::Clear));
        assert_eq!(parse_repl_slash("oi tudo bem"), None);
    }
}
