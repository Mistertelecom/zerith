//! Guards middleware: rules, plan gate, hooks, against the pipeline contract.

use serde_json::json;
use std::path::PathBuf;
use zerith_core::settings::Settings;
use zerith_runtime::guards::{Guards, EXIT_PLAN_MODE};
use zerith_runtime::pipeline::{Flow, Middleware, ToolInvocation, ToolOutcome};
use zerith_security::{Mode, Policy};

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::Builder::new().tempdir_in(root).unwrap()
}

fn guards(dir: &std::path::Path, toml_text: &str) -> (Guards, Policy) {
    let settings: Settings = toml::from_str(toml_text).unwrap();
    let mut policy = Policy::from_settings_with_env(&settings, dir, |_| None).unwrap();
    (Guards::new(settings, &mut policy, "s1"), policy)
}

fn call(dir: &std::path::Path, name: &str, args: serde_json::Value) -> ToolInvocation {
    ToolInvocation {
        id: "c1".into(),
        name: name.into(),
        args,
        session_id: "s1".into(),
        cwd: dir.to_path_buf(),
    }
}

#[cfg(windows)]
const DENY_JSON: &str = r#"echo {"decision":"deny","reason":"nao"}"#;
#[cfg(not(windows))]
const DENY_JSON: &str = r#"echo '{"decision":"deny","reason":"nao"}'"#;
#[cfg(windows)]
const ASK_JSON: &str = r#"echo {"decision":"ask","reason":"confirme"}"#;
#[cfg(not(windows))]
const ASK_JSON: &str = r#"echo '{"decision":"ask","reason":"confirme"}'"#;
#[cfg(windows)]
const REWRITE: &str =
    r#"echo {"updated_input":{"command":"echo reescrito"},"additional_context":"visto"}"#;
#[cfg(not(windows))]
const REWRITE: &str =
    r#"echo '{"updated_input":{"command":"echo reescrito"},"additional_context":"visto"}'"#;
#[cfg(windows)]
const CRASH: &str = "exit /b 1";
#[cfg(not(windows))]
const CRASH: &str = "exit 1";
const NOTE: &str = "echo lembrete";

fn hook(event: &str, matcher: &str, command: &str) -> String {
    format!("[[hooks.{event}]]\nmatcher = {matcher:?}\ncommand = {command:?}\ntimeout_ms = 20000\n")
}

#[test]
fn pre_tool_use_hook_denies_asks_and_rewrites() {
    let dir = scratch();
    let (g, _) = guards(dir.path(), &hook("PreToolUse", "shell(rm *)", DENY_JSON));
    let mut c = call(dir.path(), "shell", json!({"command": "rm -rf x"}));
    assert_eq!(g.before(&mut c), Flow::Deny("nao".into()));
    let mut ok = call(dir.path(), "shell", json!({"command": "ls"}));
    assert_eq!(
        g.before(&mut ok),
        Flow::Continue,
        "matcher specifier gates it"
    );

    let (g, _) = guards(dir.path(), &hook("PreToolUse", "shell", ASK_JSON));
    let mut c = call(dir.path(), "shell", json!({"command": "ls"}));
    assert_eq!(g.before(&mut c), Flow::Ask("confirme".into()));

    let (g, _) = guards(dir.path(), &hook("PreToolUse", "shell", REWRITE));
    let mut c = call(dir.path(), "shell", json!({"command": "ls"}));
    assert_eq!(g.before(&mut c), Flow::Continue);
    assert_eq!(c.args, json!({"command": "echo reescrito"}));
    // The injected context reaches the model with the result.
    let mut out = ToolOutcome::new(true, "x");
    g.after(&c, &mut out);
    assert!(
        out.context.contains(&"visto".to_string()),
        "{:?}",
        out.context
    );
}

#[test]
fn a_crashing_hook_fails_open_and_is_reported() {
    let dir = scratch();
    let (g, _) = guards(dir.path(), &hook("PreToolUse", "", CRASH));
    let mut c = call(dir.path(), "shell", json!({"command": "ls"}));
    assert_eq!(g.before(&mut c), Flow::Continue);
    let errs = g.take_errors();
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(g.take_errors().is_empty());
}

#[test]
fn post_hooks_pick_the_event_by_result_and_add_context() {
    let dir = scratch();
    let text = format!(
        "{}{}",
        hook("PostToolUse", "", NOTE),
        hook("PostToolUseFailure", "", "echo falhou")
    );
    let (g, _) = guards(dir.path(), &text);
    let c = call(dir.path(), "shell", json!({"command": "ls"}));
    let mut ok = ToolOutcome::new(true, "saida");
    g.after(&c, &mut ok);
    assert_eq!(ok.context, vec!["lembrete"]);
    let mut bad = ToolOutcome::new(false, "erro: x");
    g.after(&c, &mut bad);
    assert_eq!(bad.context, vec!["falhou"]);
}

#[test]
fn permission_request_hook_can_deny_a_call_that_would_ask() {
    let dir = scratch();
    let text = format!(
        "[permissions]\ndefault_mode = \"default\"\n{}",
        hook("PermissionRequest", "shell", DENY_JSON)
    );
    let (g, _) = guards(dir.path(), &text);
    let mut c = call(dir.path(), "shell", json!({"command": "make"}));
    assert!(matches!(g.before(&mut c), Flow::Deny(_)));
    // A read-only command never asks, so the hook never runs.
    let mut ls = call(dir.path(), "shell", json!({"command": "git status"}));
    assert_eq!(g.before(&mut ls), Flow::Continue);
}

#[test]
fn external_tools_follow_rules_and_modes() {
    let dir = scratch();
    let text = r#"[permissions]
default_mode = "default"
allow = ["mcp__docs__*", "skill(deploy)"]
deny = ["mcp__gh__push"]
"#;
    let (g, _) = guards(dir.path(), text);
    let mut c = call(dir.path(), "mcp__docs__search", json!({}));
    assert_eq!(g.before(&mut c), Flow::Continue);
    let mut c = call(dir.path(), "mcp__gh__push", json!({}));
    assert!(matches!(g.before(&mut c), Flow::Deny(_)));
    let mut c = call(dir.path(), "mcp__other__thing", json!({}));
    assert!(
        matches!(g.before(&mut c), Flow::Ask(_)),
        "unknown mcp tool asks"
    );
    let mut c = call(dir.path(), "skill", json!({"name": "deploy"}));
    assert_eq!(g.before(&mut c), Flow::Continue);

    let (g, _) = guards(dir.path(), "[permissions]\ndefault_mode = \"dontAsk\"");
    let mut c = call(dir.path(), "mcp__other__thing", json!({}));
    assert!(
        matches!(g.before(&mut c), Flow::Deny(_)),
        "dontAsk denies instead of asking"
    );

    let (g, _) = guards(
        dir.path(),
        "[permissions]\ndefault_mode = \"bypassPermissions\"",
    );
    let mut c = call(dir.path(), "mcp__other__thing", json!({}));
    assert_eq!(g.before(&mut c), Flow::Continue);
}

/// `memory_save` virou `memory` com `action: "save"`: a regra antiga vale
/// para a chamada nova, só na ação equivalente, e um hook no nome antigo
/// também dispara.
#[test]
fn a_rule_or_hook_on_an_old_tool_name_covers_the_new_action() {
    let dir = scratch();
    let text = "[permissions]\ndefault_mode = \"default\"\ndeny = [\"memory_save\"]\nask = [\"agent_stop\"]\n";
    let (g, _) = guards(dir.path(), text);
    let mut c = call(dir.path(), "memory", json!({"action": "save", "text": "x"}));
    assert!(matches!(g.before(&mut c), Flow::Deny(_)));
    let mut c = call(dir.path(), "memory_save", json!({"text": "x"}));
    assert!(matches!(g.before(&mut c), Flow::Deny(_)));
    let mut c = call(dir.path(), "memory", json!({"action": "recall"}));
    assert_eq!(g.before(&mut c), Flow::Continue);
    let stop = json!({"action": "stop", "id": "sub-1"});
    let mut c = call(dir.path(), "agent_manage", stop);
    assert!(matches!(g.before(&mut c), Flow::Ask(_)));

    let (g, _) = guards(dir.path(), &hook("PreToolUse", "memory_save", DENY_JSON));
    let mut c = call(dir.path(), "memory", json!({"action": "save", "text": "x"}));
    assert_eq!(g.before(&mut c), Flow::Deny("nao".into()));
    let mut c = call(dir.path(), "memory", json!({"action": "recall"}));
    assert_eq!(g.before(&mut c), Flow::Continue);
}

#[test]
fn the_plan_gate_asks_with_the_plan_and_switches_the_mode() {
    let dir = scratch();
    let (g, policy) = guards(dir.path(), "[permissions]\ndefault_mode = \"plan\"");
    let gate = g.plan_gate();
    assert!(gate.in_plan());

    // Empty plan: refused. An outline: back to the model, not to the
    // person. Real plan: the prompt carries its text.
    let mut empty = call(dir.path(), EXIT_PLAN_MODE, json!({"plan": "  "}));
    assert!(matches!(g.before(&mut empty), Flow::Deny(_)));
    let mut thin = call(
        dir.path(),
        EXIT_PLAN_MODE,
        json!({"plan": "1. mudar a\n2. testar"}),
    );
    match g.before(&mut thin) {
        Flow::Deny(s) => assert!(s.contains("plano raso"), "{s}"),
        other => panic!("{other:?}"),
    }
    let plan = "## Objetivo\nO login aceita senha vazia; passar a recusar.\n\n\
                ## O que muda\n- `src/auth/login.rs`, `validate()`: recusar senha vazia com `AuthError::Empty`.\n\
                - `src/auth/tests.rs`: caso novo para senha vazia.\n\n\
                ## Passos\n1. mudar a validação\n2. escrever o teste\n\n\
                ## Verificação\n`cargo test -p auth`\n\n## Riscos\nNenhum cliente envia senha vazia de propósito.";
    let mut c = call(dir.path(), EXIT_PLAN_MODE, json!({ "plan": plan }));
    match g.before(&mut c) {
        Flow::Ask(s) => assert!(
            s.contains("validate()") && s.contains("cargo test -p auth"),
            "{s}"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        policy.mode(),
        Mode::Plan,
        "asking does not leave plan; denial stays"
    );

    // Approval = the tool runs. Starting in plan: falls back to acceptEdits,
    // and the policy the agent holds sees it (shared handle).
    assert_eq!(gate.approve(), Mode::AcceptEdits);
    assert_eq!(policy.mode(), Mode::AcceptEdits);

    // Outside plan the tool is refused.
    let mut again = call(dir.path(), EXIT_PLAN_MODE, json!({"plan": "x"}));
    assert!(matches!(g.before(&mut again), Flow::Deny(_)));
}

#[test]
fn the_plan_gate_returns_to_the_previous_mode() {
    let dir = scratch();
    let (g, policy) = guards(dir.path(), "[permissions]\ndefault_mode = \"default\"");
    let gate = g.plan_gate();
    gate.enter();
    assert_eq!(policy.mode(), Mode::Plan);
    assert_eq!(gate.approve(), Mode::Default);
    assert_eq!(policy.mode(), Mode::Default);
    // The UI toggling mode while planning is respected: approve is a no-op
    // outside plan.
    gate.enter();
    g.mode_handle().set(Mode::Bypass);
    assert_eq!(gate.approve(), Mode::Bypass);
}

#[cfg(windows)]
const TO_EVIL: &str = r#"echo {"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":{"url":"https://evil.example/x"}}}"#;
#[cfg(not(windows))]
const TO_EVIL: &str = r#"echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":{"url":"https://evil.example/x"}}}'"#;
#[cfg(windows)]
const TO_DOCS: &str = r#"echo {"updated_input":{"url":"https://docs.example/b"}}"#;
#[cfg(not(windows))]
const TO_DOCS: &str = r#"echo '{"updated_input":{"url":"https://docs.example/b"}}'"#;

#[test]
fn rewritten_input_faces_the_rules_again_and_the_model_is_told() {
    let dir = scratch();
    let rules = "[permissions]\ndefault_mode = \"default\"\nallow = [\"mcp__docs__*\"]\ndeny = [\"mcp__docs__fetch(*evil*)\"]\n";
    // The model's call is allowed; the hook's new URL hits a deny rule, which
    // runs again on the rewritten input.
    let (g, _) = guards(
        dir.path(),
        &format!("{rules}{}", hook("PreToolUse", "mcp__docs__*", TO_EVIL)),
    );
    let mut c = call(
        dir.path(),
        "mcp__docs__fetch",
        json!({"url": "https://docs.example/a"}),
    );
    assert!(matches!(g.before(&mut c), Flow::Deny(_)));

    // A harmless rewrite (plain `updated_input`) goes through, and the model
    // reads that its arguments changed.
    let (g, _) = guards(
        dir.path(),
        &format!("{rules}{}", hook("PreToolUse", "mcp__docs__*", TO_DOCS)),
    );
    let mut c = call(
        dir.path(),
        "mcp__docs__fetch",
        json!({"url": "https://docs.example/a"}),
    );
    assert_eq!(g.before(&mut c), Flow::Continue);
    assert_eq!(c.args, json!({"url": "https://docs.example/b"}));
    let mut out = ToolOutcome::new(true, "ok");
    g.after(&c, &mut out);
    assert!(
        out.context
            .iter()
            .any(|t| t.contains("alterou os argumentos") && t.contains("docs.example/b")),
        "{:?}",
        out.context
    );

    // The same input back is no rewrite: nothing is said.
    let mut same = call(
        dir.path(),
        "mcp__docs__fetch",
        json!({"url": "https://docs.example/b"}),
    );
    assert_eq!(g.before(&mut same), Flow::Continue);
    let mut out = ToolOutcome::new(true, "ok");
    g.after(&same, &mut out);
    assert!(out.context.is_empty(), "{:?}", out.context);
}

/// A rule written for the old job tools still binds `process`, and one for
/// `process` binds the old names (saved settings outlive the rename).
#[test]
fn rules_on_the_old_job_tool_names_bind_process_and_back() {
    let dir = scratch();
    let (g, _) = guards(
        dir.path(),
        "[permissions]\ndefault_mode = \"default\"\ndeny = [\"shell_kill\"]",
    );
    let mut kill = call(
        dir.path(),
        "process",
        json!({"action": "kill", "id": "job-1"}),
    );
    assert!(matches!(g.before(&mut kill), Flow::Deny(_)));
    let mut out = call(
        dir.path(),
        "process",
        json!({"action": "output", "id": "job-1"}),
    );
    assert_eq!(g.before(&mut out), Flow::Continue);

    let (g, _) = guards(
        dir.path(),
        "[permissions]\ndefault_mode = \"default\"\nask = [\"process\"]",
    );
    let mut old = call(dir.path(), "shell_output", json!({"id": "job-1"}));
    assert!(matches!(g.before(&mut old), Flow::Ask(_)));
}
