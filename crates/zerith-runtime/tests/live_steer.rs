//! A message sent mid-turn against a real OpenAI-compatible endpoint: the
//! model must stop its plan and reply. With the hint alone, deepseek-v4.1-flash
//! still ran 8-18 tools after the interrupt (32 without it); with the forced
//! text reply, 0 in 4 of 4 runs. Ignored by default: it needs a server
//! and spends tokens.
//!
//! ```text
//! ZERITH_LIVE_URL=https://openrouter.ai/api/v1 ZERITH_LIVE_MODEL=<id> \
//!   cargo test -p zerith-runtime --test live_steer -- --ignored --nocapture
//! ```

use zerith_providers::{Cancel, Client, ProviderConfig, ProviderKind};
use zerith_runtime::{inbox_channel, run_agent_turn, AgentOptions, RunEvent};
use zerith_security::{preset, Mode, Policy};
use zerith_sessions::{SessionSource, Store};
use zerith_tools::Registry;

#[test]
#[ignore = "needs ZERITH_LIVE_URL and ZERITH_LIVE_MODEL"]
fn a_real_model_stops_and_replies_when_the_user_interrupts() {
    let (Ok(url), Ok(model)) = (
        std::env::var("ZERITH_LIVE_URL"),
        std::env::var("ZERITH_LIVE_MODEL"),
    ) else {
        eprintln!("skipped: set ZERITH_LIVE_URL and ZERITH_LIVE_MODEL");
        return;
    };
    let mut cfg = ProviderConfig::new(ProviderKind::Ollama);
    cfg.base_url = url;
    cfg.api_key = zerith_core::secrets::resolve_api_key("openrouter", None)
        .ok()
        .flatten();
    let client = Client::new(cfg).unwrap();
    let store = Store::open_in_memory().unwrap();
    let sid = store
        .create_session("live", SessionSource::Native)
        .unwrap()
        .id;
    // The crate itself as the workspace: plenty to read, nothing to write.
    let ws = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let policy = Policy::new(preset("read-only").unwrap(), Mode::Default, &ws);
    let reg = Registry::new();
    let (tx, rx) = inbox_channel();
    let mut calls = 0usize;
    let mut calls_after = None;

    let report = run_agent_turn(
        &store,
        &client,
        Default::default(),
        AgentOptions {
            tools: Some(&reg),
            policy: Some(&policy),
            inbox: Some(&rx),
            max_steps: 25,
            ..Default::default()
        },
        &sid,
        &model,
        "Leia todos os arquivos .rs de src/ um por um e faça uma auditoria completa, \
         arquivo por arquivo.",
        &Cancel::default(),
        |e| match e {
            RunEvent::ToolCall { name, .. } => {
                calls += 1;
                if let Some(n) = calls_after.as_mut() {
                    *n += 1;
                }
                eprintln!("ferramenta {calls}: {name}");
                // The message from the real session: ambiguous, mid-work.
                if calls == 5 {
                    tx.send("so pedir para analisar o codigo oque esta fazendo");
                }
            }
            RunEvent::Steered { text } => {
                eprintln!("[steer] {text}");
                calls_after = Some(0);
            }
            _ => {}
        },
    )
    .unwrap();
    eprintln!(
        "depois do steer: {calls_after:?} chamadas\nresposta: {}",
        report.text
    );

    let after = calls_after.expect("the steer never reached the turn");
    assert!(
        after <= 1,
        "kept working after the interrupt: {after} calls"
    );
    assert!(!report.text.trim().is_empty());
}
