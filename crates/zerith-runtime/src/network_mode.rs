//! The network mode: a combo with `network = true`, picked in the chat, runs
//! network work on two models. The judge (`models`) reasons, decides and
//! makes every change; the executor (`subagent_model`) only reads devices.
//!
//! - A simple lookup is answered by the executor alone, when the decision
//!   model is confident that it is one. With no decision model, or no answer,
//!   the judge runs.
//! - A problem with an unknown cause goes through `investigate`: the judge
//!   writes hypotheses, executors test them in parallel ([`crate::case`]).
//! - The executor never changes anything: such a call is dropped before it
//!   runs and the step is asked again of the judge, which then keeps the
//!   turn. The same happens after repeated failures or a long turn.

use serde_json::Value;
use zerith_core::Settings;
use zerith_providers::{gateway::Gateway, Cancel, ProviderConfig, ToolCall};
use zerith_tools::network::NetCmdRisk;

use crate::decision::DecisionClient;

/// A prompt this size is already cached on the main model; reading it cold on
/// another one costs more time than the quicker answer gives back.
// ponytail: one fixed line; per-model cold-read speed if it ever matters.
const MAX_CONTEXT: usize = 100_000;
/// Room a lookup needs on top of its first request. Growing past it is not
/// fatal: the refused step goes to the main model like any other error.
const HEADROOM: usize = 30_000;
/// Failed calls after which the main model takes over.
const MAX_FAILED: usize = 3;
/// A lookup that needs more steps than this was not simple.
const MAX_STEPS: usize = 12;

/// Whether `model` names a network mode combo.
pub(crate) fn active(settings: Option<&Settings>, model: &str) -> bool {
    settings
        .and_then(|s| s.routing.combo(model.trim()))
        .is_some_and(|c| c.network && !c.models.is_empty())
}

/// What the judge reads each turn of this mode (cached: it never changes).
pub(crate) const RULES: &str = "# Modo Rede\nVocê é o julgador: raciocina, decide e faz as alterações. O executor é um modelo mais rápido que só lê os equipamentos.\n- Consulta direta ou causa já evidente: resolva você mesmo, em poucos comandos agrupados.\n- Causa desconhecida com duas ou mais explicações plausíveis: use `investigate`. Escolha hipóteses que dividem o problema (física, camada 2, autenticação, rota, serviço), não variações da mesma, e diga em cada `check` o equipamento e o resultado que confirma ou descarta.\n- Depois de cada rodada, escreva em uma ou duas frases o parecer parcial: a causa mais provável e o que falta. Se duas rodadas não provarem a causa, entregue o melhor parecer com o grau de certeza em vez de continuar em silêncio.\n- O quadro é a memória do caso: não refaça consulta que já tem prova nele.\n- Com a causa provada, corrija, confira que o sintoma sumiu e encerre com `verdict`.";

/// The executor model, when `model` names a network mode combo with one.
pub(crate) fn executor<'a>(settings: Option<&'a Settings>, model: &str) -> Option<&'a str> {
    settings?
        .routing
        .combo(model.trim())
        .filter(|c| c.network && !c.models.is_empty())?
        .subagent_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
}

pub(crate) struct Request<'a> {
    pub prompt: &'a str,
    pub recent: &'a str,
    /// Estimated tokens of the first request.
    pub context: usize,
    pub main_sees_images: bool,
}

/// The executor's gateway when this turn may start on it.
pub(crate) fn pick(
    settings: Option<&Settings>,
    model: &str,
    decision: Option<&DecisionClient>,
    fallback: &ProviderConfig,
    req: &Request<'_>,
    cancel: &Cancel,
) -> Option<Gateway> {
    let fast = executor(settings, model)?;
    if req.context > MAX_CONTEXT
        || crate::decision::heuristic_effort(req.prompt) == "high"
        || crate::vision::has_local_image_ref(req.prompt)
    {
        return None;
    }
    let (gateway, _) = crate::resolve_gateway(settings?, fast, fallback);
    let first = gateway.candidates.first()?;
    let window = first
        .config
        .context_limit
        .or_else(|| zerith_providers::models::context_window(&first.model))
        .map_or(crate::compact::DEFAULT_CONTEXT, |w| w as usize);
    if !fits(req.context, window)
        || (req.main_sees_images
            && !crate::vision::model_supports_vision(first.config.kind, &first.model))
    {
        return None;
    }
    decision?
        .is_simple_lookup(req.prompt, req.recent, cancel)
        .then_some(gateway)
}

/// Tools an investigation child gets, all of them guarded by [`only_reads`].
pub(crate) const CHILD_TOOLS: &[&str] = &[
    "net_connect",
    "net_inventory",
    "terminal_batch",
    "terminal_close",
    "net_probe",
    "net_path",
    "net_dns",
    "net_snmp",
    "net_zabbix",
    "net_api",
    "skill",
    "skill_search",
    "read_file",
    "grep",
    "sleep",
];

/// Refuses, in an investigation child, whatever is not proven to only read.
pub(crate) struct ReadsOnly;

impl crate::Middleware for ReadsOnly {
    fn before(&self, call: &mut crate::ToolInvocation) -> crate::Flow {
        if only_reads(&call.name, &call.args) {
            return crate::Flow::Continue;
        }
        crate::Flow::Deny(
            "a investigação só lê. Se a hipótese depende de uma alteração, diga isso no resultado; quem altera é o julgador.".into(),
        )
    }
}

fn fits(context: usize, window: usize) -> bool {
    context + HEADROOM <= window
}

/// Whether the main model must take over before these calls run.
pub(crate) fn needs_main(calls: &[ToolCall]) -> bool {
    calls.iter().any(|c| {
        let args = serde_json::from_str(&c.arguments).unwrap_or(Value::Null);
        !only_reads(&c.name, &args)
    })
}

/// Whether the main model must take over before the next step.
pub(crate) fn spent(step: usize, failed: usize) -> bool {
    step > MAX_STEPS || failed >= MAX_FAILED
}

/// An allow-list: a tool nobody listed counts as a change.
pub(crate) fn only_reads(tool: &str, args: &Value) -> bool {
    if let Some((risk, _, _)) = crate::pipeline::classify_terminal_call(tool, args) {
        return risk == NetCmdRisk::ReadOnly;
    }
    match tool {
        "read_file" | "grep" | "glob" | "list_dir" | "skill" | "skill_search"
        | "session_search" | "memory_search" | "web_search" | "web_fetch" | "net_connect"
        | "net_backup" | "net_probe" | "net_path" | "net_dns" | "net_ip_intel" | "net_diff"
        | "terminal_close" | "terminal_list" | "sleep" | "ask_user" | "task_plan" => true,
        "net_inventory" => args
            .get("action")
            .and_then(Value::as_str)
            .is_none_or(|a| a.eq_ignore_ascii_case("list")),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_network_combo_routes() {
        let mut s = Settings::default();
        s.routing.combos.push(zerith_core::ComboEntry {
            name: "Modo Rede".into(),
            models: vec!["conta:grande".into()],
            network: true,
            subagent_model: Some("conta:pequeno".into()),
        });
        s.routing.combos.push(zerith_core::ComboEntry {
            name: "Normal".into(),
            models: vec!["conta:grande".into()],
            subagent_model: Some("conta:pequeno".into()),
            ..Default::default()
        });
        assert_eq!(executor(Some(&s), "Modo Rede"), Some("conta:pequeno"));
        assert_eq!(executor(Some(&s), "Normal"), None);
        assert_eq!(executor(Some(&s), "conta:grande"), None);
        assert_eq!(executor(None, "Modo Rede"), None);
        // Without a decision model nothing is assumed simple.
        let req = Request {
            prompt: "qual o sinal da ONT?",
            recent: "",
            context: 10_000,
            main_sees_images: false,
        };
        let cfg = ProviderConfig::default();
        assert!(pick(Some(&s), "Modo Rede", None, &cfg, &req, &Cancel::default()).is_none());
    }

    #[test]
    fn anything_that_may_change_something_goes_to_the_main_model() {
        let call = |name: &str, args: Value| {
            vec![ToolCall {
                id: "1".into(),
                name: name.into(),
                arguments: args.to_string(),
            }]
        };
        for (name, args) in [
            (
                "terminal_batch",
                json!({"id": "t", "vendor": "huawei", "commands": ["undo vlan 10"]}),
            ),
            ("terminal_send", json!({"id": "t", "secret": "senha"})),
            ("net_change", json!({"commands": ["vlan 10"]})),
            ("net_api", json!({"method": "POST", "url": "https://x/y"})),
            ("net_inventory", json!({"action": "remove", "name": "x"})),
            ("execute_code", json!({"routine": "autorizar"})),
            ("shell", json!({"command": "ls"})),
            ("write_file", json!({"path": "a"})),
            ("ferramenta_nova", json!({})),
        ] {
            assert!(needs_main(&call(name, args)), "{name}");
        }
        for (name, args) in [
            ("read_file", json!({"path": "a"})),
            ("net_connect", json!({"device": "olt"})),
            ("net_inventory", json!({"query": "olt"})),
        ] {
            assert!(!needs_main(&call(name, args)), "{name}");
        }
        assert!(!needs_main(&[]));
    }

    #[test]
    fn a_smaller_window_is_fine_while_the_request_fits() {
        assert!(fits(60_000, 131_072));
        assert!(!fits(60_000, 64_000));
    }

    #[test]
    fn a_turn_that_drags_on_or_fails_is_handed_over() {
        assert!(!spent(3, 2));
        assert!(spent(3, 3));
        assert!(spent(13, 0));
    }
}
