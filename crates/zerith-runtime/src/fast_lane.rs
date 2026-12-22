//! Fast mode: a combo with `fast_model` answers simple lookups on a smaller,
//! quicker model and leaves everything else to its main one.
//!
//! The person chooses it by picking the combo; a plain model never routes.
//! Two rules keep the smaller model from costing quality:
//! - it starts a turn only when the decision model is confident the request is
//!   a simple lookup; with no decision model, or no answer, the main one runs;
//! - it only ever *reads*. A call that could change anything is dropped before
//!   it runs and the step is asked again of the main model, which then keeps
//!   the turn. The same happens after repeated failures or a long turn.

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

/// The combo's `fast_model`, when `model` names such a combo.
pub(crate) fn configured<'a>(settings: Option<&'a Settings>, model: &str) -> Option<&'a str> {
    settings?
        .routing
        .combo(model.trim())
        .filter(|c| !c.models.is_empty())?
        .fast_model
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

/// The gateway of the fast model when this turn may start on it.
pub(crate) fn pick(
    settings: Option<&Settings>,
    model: &str,
    decision: Option<&DecisionClient>,
    fallback: &ProviderConfig,
    req: &Request<'_>,
    cancel: &Cancel,
) -> Option<Gateway> {
    let fast = configured(settings, model)?;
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
fn only_reads(tool: &str, args: &Value) -> bool {
    if let Some((risk, _, _)) = crate::pipeline::classify_terminal_call(tool, args) {
        return risk == NetCmdRisk::ReadOnly;
    }
    match tool {
        "read_file" | "grep" | "glob" | "list_dir" | "skill" | "skill_search"
        | "session_search" | "memory_search" | "web_search" | "web_fetch" | "net_connect"
        | "net_backup" | "terminal_close" | "terminal_list" | "sleep" | "ask_user"
        | "task_plan" => true,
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
    fn only_a_combo_with_a_fast_model_routes() {
        let mut s = Settings::default();
        s.routing.combos.push(zerith_core::ComboEntry {
            name: "Rede Rápida".into(),
            models: vec!["conta:grande".into()],
            fast_model: Some("conta:pequeno".into()),
            ..Default::default()
        });
        s.routing.combos.push(zerith_core::ComboEntry {
            name: "Normal".into(),
            models: vec!["conta:grande".into()],
            ..Default::default()
        });
        assert_eq!(configured(Some(&s), "Rede Rápida"), Some("conta:pequeno"));
        assert_eq!(configured(Some(&s), "Normal"), None);
        assert_eq!(configured(Some(&s), "conta:grande"), None);
        assert_eq!(configured(None, "Rede Rápida"), None);
        // Without a decision model nothing is assumed simple.
        let req = Request {
            prompt: "qual o sinal da ONT?",
            recent: "",
            context: 10_000,
            main_sees_images: false,
        };
        let cfg = ProviderConfig::default();
        assert!(pick(
            Some(&s),
            "Rede Rápida",
            None,
            &cfg,
            &req,
            &Cancel::default()
        )
        .is_none());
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
