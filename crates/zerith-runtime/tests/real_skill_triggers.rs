//! Diagnostic (ignored by default): checks the *real* user library at
//! `Paths::resolve().skills()` — the one the desktop app uses — to prove the
//! newly bundled skills are enabled, appear in the prompt catalog, and are
//! reachable by `skill_search` for representative requests.
//!
//! Run with:
//!   cargo test -p zerith-runtime --test real_skill_triggers -- --ignored --nocapture

use zerith_runtime::{build_prompt_context, TurnContext};

const NEW_SKILLS: &[&str] = &[
    "rust-best-practices",
    "rust-review",
    "rust-port",
    "brainstorming",
    "requesting-code-review",
    "receiving-code-review",
    "subagent-driven-development",
    "thinking-five-whys-plus",
    "thinking-kepner-tregoe",
    "thinking-map-territory",
    "thinking-reversibility",
    "thinking-ooda",
    "pg-indexing",
    "pg-query-patterns",
    "pg-online-migrations",
    "pg-transactions-and-locking",
    "db-explain",
    "subnet-calculator",
    "fwrule-analyzer",
    "rfc-lookup",
    "bgp-registry-intel",
    "eve-lab-topology-design",
];

#[test]
#[ignore = "usa a biblioteca de skills do usuário"]
fn the_new_skills_are_enabled_and_reachable() {
    let paths = zerith_core::Paths::resolve();
    let lib = zerith_skills::Library::open(paths.skills()).expect("abrir a biblioteca do usuário");
    let enabled: Vec<String> = lib
        .enabled()
        .expect("ler skills habilitadas")
        .into_iter()
        .map(|s| s.name)
        .collect();

    for name in NEW_SKILLS {
        assert!(
            enabled.iter().any(|n| n == name),
            "skill {name} não está habilitada (total habilitado: {})",
            enabled.len()
        );
    }
    println!("{} skills habilitadas", enabled.len());

    let built = build_prompt_context(
        "t",
        TurnContext {
            skills: Some(&lib),
            no_project_instructions: true,
            ..TurnContext::default()
        },
        true,
        "s",
        "corrija este bug em Rust e depois revise o PR",
    );
    let prompt = format!(
        "{}{}",
        built.static_system,
        built.dynamic_reminder.unwrap_or_default()
    );
    for name in [
        "rust-best-practices",
        "systematic-debugging",
        "requesting-code-review",
        "brainstorming",
    ] {
        assert!(
            prompt.contains(name),
            "a skill {name} não aparece no prompt montado"
        );
    }
    assert!(
        prompt.contains("[Skills de raciocínio]"),
        "a seção de roteamento não apareceu"
    );
    println!("prompt ok ({} chars)", prompt.len());

    let cases: &[(&str, &str)] = &[
        (
            "corrija este bug no código Rust, o teste falha",
            "rust-best-practices",
        ),
        ("revise este código Rust antes do merge", "rust-review"),
        (
            "vamos planejar uma feature nova, ainda não sei o escopo",
            "brainstorming",
        ),
        ("revise este PR antes de abrir", "requesting-code-review"),
        (
            "execute o plano com subagentes, uma tarefa por vez",
            "subagent-driven-development",
        ),
        ("revise esta consulta PostgreSQL lenta", "pg-indexing"),
        (
            "preciso de uma migração em tabela de produção no Postgres",
            "pg-online-migrations",
        ),
        (
            "por que esse defeito só acontece em um cliente?",
            "thinking-kepner-tregoe",
        ),
        (
            "a documentação diz uma coisa e o equipamento faz outra",
            "thinking-map-territory",
        ),
        (
            "decisão de arquitetura difícil de reverter",
            "thinking-reversibility",
        ),
        (
            "calcule a sub-rede 10.0.0.0/26 e o wildcard",
            "subnet-calculator",
        ),
        (
            "analise se estas regras de firewall se sobrepõem",
            "fwrule-analyzer",
        ),
        (
            "valide a origem RPKI do prefixo e o ASN",
            "bgp-registry-intel",
        ),
        ("cite a RFC 8200 seção 4", "rfc-lookup"),
        (
            "valide a topologia do lab EVE-NG",
            "eve-lab-topology-design",
        ),
    ];
    let mut misses = Vec::new();
    for (query, want) in cases {
        let hits = zerith_skills::search::search(&lib, query, 8);
        let names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
        if names.contains(want) {
            println!("ok: {query:?} -> {want}");
        } else {
            misses.push(format!("{query:?} -> {want} (top 8: {names:?})"));
        }
    }
    assert!(
        misses.is_empty(),
        "buscas sem a skill esperada:\n{}",
        misses.join("\n")
    );
}
