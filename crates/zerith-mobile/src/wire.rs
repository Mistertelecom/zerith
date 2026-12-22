//! Provider/account/OAuth resolution for the mobile backend, copied from
//! `zerith-desktop/src/wire.rs` (so the phone runs turns with the same
//! providers, keys, accounts and routing as the desktop window) plus the
//! read-only model list shown in `GET /v1/bootstrap`.
//!
//! Nothing here returns key material: [`configured_providers_from`] resolves
//! keys from the environment/keyring into memory only, and the bootstrap
//! entries carry ids and labels only.

use std::collections::HashSet;
use std::path::Path;

use serde::Serialize;
use zerith_core::settings::{self, AuthMode as AuthModeSettings, ProviderEntry, WireProtocol};
use zerith_core::Settings;
use zerith_providers::{
    infer_provider, AuthMode, ModelSpec, OAuthTool, Protocol, ProviderConfig, ProviderKind,
};

fn kind_of(name: &str) -> ProviderKind {
    ProviderKind::parse(name)
}

fn wire_to_protocol(p: WireProtocol) -> Protocol {
    match p {
        WireProtocol::OpenAi => Protocol::OpenAi,
        WireProtocol::Anthropic => Protocol::Anthropic,
    }
}

fn canonical_provider(raw: &str) -> String {
    let kind = ProviderKind::parse(raw);
    if kind == ProviderKind::Custom {
        raw.trim().to_string()
    } else {
        kind.as_str().to_string()
    }
}

fn dedup_accounts(accounts: &[settings::AccountEntry]) -> Vec<settings::AccountEntry> {
    let mut seen = HashSet::new();
    let mut rev = Vec::new();
    for acc in accounts.iter().rev() {
        if !acc.id.is_empty() && seen.insert(acc.id.clone()) {
            rev.push(acc.clone());
        }
    }
    rev.reverse();
    rev
}

fn apply_account_defaults(
    c: &mut ProviderConfig,
    acc: &settings::AccountEntry,
    allow_url_override: bool,
) {
    if let Some(p) = acc.protocol {
        c.protocol = wire_to_protocol(p);
    }
    if allow_url_override {
        if let Some(u) = acc
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            c.base_url = u.to_string();
        }
    }
    if c.default_model.is_none() {
        c.default_model = acc
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if c.account_id.is_none() {
        c.account_id = Some(acc.id.clone());
    }
}

/// Providers: the environment's one first (what the CLI uses), then every
/// `[[providers]]` entry from the settings layers and providers referenced by
/// `[[accounts]]` / `[routing] main_model`. When `ZERITH_PROVIDER` is unset
/// and `routing.main_model` or `accounts` names a primary provider, that
/// provider is promoted first so the backend targets it by default. Keys come
/// from `ZERITH_API_KEY` or the OS keyring, never from a file.
///
/// Copied from `zerith-desktop/src/wire.rs` (the desktop crate is Tauri and
/// cannot be depended on here).
pub fn configured_providers(st: &Settings, root: &Path) -> Vec<ProviderConfig> {
    let _ = root;
    configured_providers_from(st)
}

/// Resolves configured providers using an already-loaded [`Settings`] snapshot
/// so turns do not parse TOML files twice.
pub fn configured_providers_from(st: &Settings) -> Vec<ProviderConfig> {
    let env_provider_set = std::env::var("ZERITH_PROVIDER").is_ok_and(|v| !v.trim().is_empty());
    let env_url_set = std::env::var("ZERITH_BASE_URL").is_ok_and(|v| !v.trim().is_empty());
    let mut env = ProviderConfig::from_env();
    if env.default_model.is_none() {
        env.default_model = st.model.clone();
    }
    let env_name = env.name.clone();
    let mut out = vec![env];
    for e in &st.providers {
        let mut c = ProviderConfig::new(kind_of(&e.name));
        c.name = e.name.clone();
        if let Some(u) = &e.base_url {
            c.base_url = u.clone();
        }
        if let Some(p) = e.protocol {
            c.protocol = wire_to_protocol(p);
        }
        c.default_model = e.default_model.clone();
        if let Some(t) = e.timeout_ms {
            c.timeout_ms = t;
        }
        c.context_limit = e.context_limit;
        match out.iter_mut().find(|o| o.name == c.name) {
            Some(slot) => *slot = c,
            None => out.push(c),
        }
    }

    let accounts = dedup_accounts(&st.accounts);
    for acc in &accounts {
        let prov_name = canonical_provider(&acc.provider);
        if prov_name.is_empty() {
            continue;
        }
        if let Some(slot) = out
            .iter_mut()
            .find(|o| o.name.eq_ignore_ascii_case(&prov_name))
        {
            if st.provider_entry(&slot.name).is_none() {
                let is_env_slot = slot.name == env_name && (env_provider_set || env_url_set);
                apply_account_defaults(slot, acc, !is_env_slot);
            } else if slot.default_model.is_none() {
                slot.default_model = acc.default_model.clone();
            }
        } else {
            let mut c = ProviderConfig::new(kind_of(&prov_name));
            c.name = prov_name;
            apply_account_defaults(&mut c, acc, true);
            out.push(c);
        }
    }

    let account_ids: Vec<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
    let main_from_routing: Option<(String, Option<String>)> = st
        .routing
        .main_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| {
            let spec = ModelSpec::parse_with_accounts(raw, &account_ids);
            let model_opt = (!spec.model.trim().is_empty()).then(|| spec.model.trim().to_string());
            if let Some(aid) = &spec.account_id {
                accounts
                    .iter()
                    .find(|a| a.id == *aid)
                    .map(|acc| (canonical_provider(&acc.provider), model_opt.clone()))
            } else if let Some(p) = &spec.provider {
                Some((canonical_provider(p), model_opt))
            } else {
                infer_provider(&spec.model).map(|k| (k.as_str().to_string(), model_opt))
            }
        });

    let primary = main_from_routing.or_else(|| {
        accounts
            .iter()
            .filter(|a| a.enabled)
            .min_by_key(|a| a.priority)
            .or_else(|| accounts.first())
            .map(|acc| (canonical_provider(&acc.provider), acc.default_model.clone()))
            .filter(|(p, _)| !p.is_empty())
    });

    if let Some((primary_name, primary_model)) = primary {
        let pos = if let Some(idx) = out
            .iter()
            .position(|o| o.name.eq_ignore_ascii_case(&primary_name))
        {
            if out[idx].default_model.is_none() {
                out[idx].default_model = primary_model;
            }
            idx
        } else {
            let mut c = ProviderConfig::new(kind_of(&primary_name));
            c.name = primary_name;
            c.default_model = primary_model;
            out.push(c);
            out.len() - 1
        };
        if !env_provider_set && pos != 0 {
            let p = out.remove(pos);
            out.insert(0, p);
        }
    }

    for c in &mut out {
        if c.api_key.is_none() {
            let key_ref = st
                .provider_entry(&c.name)
                .and_then(|p| p.api_key_ref.clone())
                .or_else(|| {
                    accounts
                        .iter()
                        .filter(|a| a.enabled && canonical_provider(&a.provider) == c.name)
                        .min_by_key(|a| a.priority)
                        .or_else(|| {
                            accounts
                                .iter()
                                .find(|a| canonical_provider(&a.provider) == c.name)
                        })
                        .map(|a| a.api_key_ref.clone().unwrap_or_else(|| a.id.clone()))
                });
            c.api_key = zerith_core::secrets::resolve_api_key(&c.name, key_ref.as_deref())
                .ok()
                .flatten()
                .or_else(|| {
                    key_ref
                        .as_deref()
                        .filter(|r| !r.eq_ignore_ascii_case(&c.name))
                        .and_then(|_| {
                            zerith_core::secrets::resolve_api_key(&c.name, None)
                                .ok()
                                .flatten()
                        })
                });
        }
    }
    out
}

/// Reference to `AuthModeSettings`/`ProviderEntry`/`OAuthTool` so the copied
/// module keeps the same imports as the desktop one and future syncs are
/// mechanical (they are used by the desktop's save/login helpers, not here).
#[allow(dead_code)]
fn _same_types_as_desktop(
    _: Option<AuthModeSettings>,
    _: Option<&ProviderEntry>,
    _: Option<AuthMode>,
    _: Option<OAuthTool>,
) {
}

// ---------------------------------------------------------------------------
// Model list for `GET /v1/bootstrap`
// ---------------------------------------------------------------------------

/// One entry of `bootstrap.models`. `id` is exactly what
/// `POST /v1/sessions/:id/turns {model}` accepts.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelEntry {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub account_id: Option<String>,
    pub is_default: bool,
}

/// Human name of a provider for display (`anthropic` -> `Anthropic`).
pub fn provider_display(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "claude" => "Anthropic".to_string(),
        "openai" => "OpenAI".to_string(),
        "deepseek" => "DeepSeek".to_string(),
        "gemini" | "google" => "Gemini".to_string(),
        "openrouter" => "OpenRouter".to_string(),
        "ollama" => "Ollama".to_string(),
        "lmstudio" | "lm-studio" => "LM Studio".to_string(),
        "codex" => "Codex".to_string(),
        "antigravity" => "Antigravity".to_string(),
        "muse" => "Muse".to_string(),
        "combo" => "Combo".to_string(),
        "custom" => "Personalizado".to_string(),
        "" => "Zerith".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Zerith".to_string(),
            }
        }
    }
}

/// Canonical provider name for a model spec (`conta:modelo`,
/// `provedor/modelo`, bare model), as stored in `SessionSummary.provider`.
pub fn provider_for_model(settings: &Settings, model: &str) -> Option<String> {
    let accounts = dedup_accounts(&settings.accounts);
    let ids: Vec<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
    let spec = ModelSpec::parse_with_accounts(model.trim(), &ids);
    if let Some(aid) = &spec.account_id {
        if let Some(acc) = accounts.iter().find(|a| a.id == *aid) {
            let p = canonical_provider(&acc.provider);
            if !p.is_empty() {
                return Some(p);
            }
        }
    }
    if let Some(p) = &spec.provider {
        let c = canonical_provider(p);
        if !c.is_empty() {
            return Some(c);
        }
    }
    if let Some(k) = infer_provider(&spec.model) {
        return Some(k.as_str().to_string());
    }
    if let Ok(p) = std::env::var("ZERITH_PROVIDER") {
        let t = p.trim();
        if !t.is_empty() {
            return Some(canonical_provider(t));
        }
    }
    if let Some(p) = settings
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(canonical_provider(p));
    }
    None
}

/// The default model: `routing.main_model`, else `settings.model`, else
/// `ZERITH_MODEL`, else the first enabled account's default, else the first
/// configured provider entry's default. `None` when nothing is configured.
pub fn default_model(settings: &Settings) -> Option<String> {
    let non_empty = |v: Option<&str>| {
        v.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    if let Some(m) = non_empty(settings.routing.main_model.as_deref()) {
        return Some(m);
    }
    if let Some(m) = non_empty(settings.model.as_deref()) {
        return Some(m);
    }
    if let Some(m) = non_empty(std::env::var("ZERITH_MODEL").ok().as_deref()) {
        return Some(m);
    }
    let mut accounts = dedup_accounts(&settings.accounts);
    accounts.sort_by_key(|a| a.priority);
    for acc in accounts
        .iter()
        .filter(|a| a.enabled && !a.id.trim().is_empty())
    {
        let id = acc.id.trim();
        let model = non_empty(acc.default_model.as_deref()).or_else(|| {
            non_empty(
                acc.enabled_models
                    .iter()
                    .map(|s| s.as_str())
                    .find(|s| !s.trim().is_empty()),
            )
        });
        if let Some(m) = model {
            return Some(if m.starts_with(&format!("{id}:")) {
                m
            } else {
                format!("{id}:{m}")
            });
        }
    }
    // A provider entry chosen by `settings.provider` (no accounts configured).
    maybe_provider_default(settings).map(|(_, m)| m)
}

/// `(provider_name, default_model)` of the provider entry selected by
/// `settings.provider` (or the first provider entry with a default model).
fn maybe_provider_default(settings: &Settings) -> Option<(String, String)> {
    let chosen = settings
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let entry = match chosen {
        Some(name) => settings.provider_entry(name),
        None => settings.providers.iter().find(|p| {
            p.default_model
                .as_deref()
                .map(str::trim)
                .is_some_and(|m| !m.is_empty())
        }),
    }?;
    let model = entry
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    Some((chosen.unwrap_or(&entry.name).to_string(), model))
}

/// Splits a model spec into `(model part, account id)` for display.
fn model_part(settings: &Settings, raw: &str) -> (String, Option<String>) {
    let accounts = dedup_accounts(&settings.accounts);
    let ids: Vec<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
    let spec = ModelSpec::parse_with_accounts(raw.trim(), &ids);
    let part = spec.model.trim().to_string();
    let account = spec.account_id.or_else(|| {
        accounts
            .iter()
            .find(|a| raw.trim().starts_with(&format!("{}:", a.id)))
            .map(|a| a.id.clone())
    });
    (part, account)
}

/// Turns a model id into a readable label: `claude-opus-5-5` ->
/// `Claude Opus 5.5`, `gpt-5.4-mini` -> `GPT 5.4 Mini`. Unknown shapes are
/// shown as-is; the raw model part is never lost.
pub fn pretty_model_label(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    // The last path segment is the model (`openrouter/anthropic/claude-...`).
    let base = raw.rsplit('/').next().unwrap_or(raw);
    // A remaining colon is an Ollama tag (`qwen3:8b`): keep it verbatim.
    if base.contains(':') {
        return base.to_string();
    }
    let mut out: Vec<String> = Vec::new();
    let mut last_numeric = false;
    for tok in base.split('-').filter(|t| !t.is_empty()) {
        let is_version = tok.chars().all(|c| c.is_ascii_digit() || c == '.')
            && tok.chars().any(|c| c.is_ascii_digit());
        if is_version {
            // `5-5` is a dotted version (`5.5`); a long numeric run such as a
            // date suffix (`4-5-20251001`) stays a separate word.
            if last_numeric && tok.len() <= 2 && tok.chars().all(|c| c.is_ascii_digit()) {
                if let Some(last) = out.last_mut() {
                    last.push('.');
                    last.push_str(tok);
                }
            } else {
                out.push(tok.to_string());
            }
            last_numeric = true;
            continue;
        }
        last_numeric = false;
        let word = match tok.to_ascii_lowercase().as_str() {
            "claude" => "Claude".to_string(),
            "gpt" => "GPT".to_string(),
            "deepseek" => "DeepSeek".to_string(),
            "gemini" => "Gemini".to_string(),
            "openrouter" => "OpenRouter".to_string(),
            "qwen" => "Qwen".to_string(),
            "kimi" => "Kimi".to_string(),
            "glm" => "GLM".to_string(),
            "grok" => "Grok".to_string(),
            "llama" => "Llama".to_string(),
            "mistral" => "Mistral".to_string(),
            "opus" => "Opus".to_string(),
            "sonnet" => "Sonnet".to_string(),
            "haiku" => "Haiku".to_string(),
            "fable" => "Fable".to_string(),
            "mini" => "Mini".to_string(),
            "nano" => "Nano".to_string(),
            "flash" => "Flash".to_string(),
            "pro" => "Pro".to_string(),
            "preview" => "Preview".to_string(),
            "latest" => "Latest".to_string(),
            "chat" => "Chat".to_string(),
            "codex" => "Codex".to_string(),
            "reasoner" => "Reasoner".to_string(),
            "turbo" => "Turbo".to_string(),
            "max" => "Max".to_string(),
            other => {
                let mut chars = other.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            }
        };
        out.push(word);
    }
    if out.is_empty() {
        raw.to_string()
    } else {
        out.join(" ")
    }
}

fn entry(
    id: String,
    label: String,
    provider: String,
    account_id: Option<String>,
    is_default: bool,
) -> ModelEntry {
    ModelEntry {
        id,
        label,
        provider,
        account_id,
        is_default,
    }
}

/// Builds `(models, defaultModel)` from the enabled accounts, the
/// `routing.main_model` and the routing combos.
///
/// - The default model comes first, with `isDefault: true`.
/// - Every enabled account contributes its `enabled_models` (or its
///   `default_model` when the whitelist is empty), as `conta:modelo`.
/// - Every routing combo contributes an entry whose id is the combo name.
/// - Entries are not deduplicated by id: the default may appear again as an
///   account entry (the contract explicitly allows that); exact duplicates are
///   dropped.
pub fn build_models(settings: &Settings) -> (Vec<ModelEntry>, Option<String>) {
    let default = default_model(settings);
    let mut out: Vec<ModelEntry> = Vec::new();
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    let mut push = |entry: ModelEntry| {
        let key = (
            entry.id.clone(),
            entry.account_id.clone().unwrap_or_default(),
            entry.provider.clone(),
        );
        if seen.insert(key) {
            out.push(entry);
        }
    };
    let is_default = |id: &str| default.as_deref() == Some(id);

    if let Some(d) = &default {
        let (part, account) = model_part(settings, d);
        let is_combo = settings
            .routing
            .combos
            .iter()
            .any(|c| c.name.trim() == d.trim());
        if is_combo {
            push(entry(d.clone(), d.clone(), "Combo".to_string(), None, true));
        } else {
            let provider = provider_for_model(settings, d)
                .map(|p| provider_display(&p))
                .unwrap_or_else(|| "Zerith".to_string());
            push(entry(
                d.clone(),
                pretty_model_label(&part),
                provider,
                account,
                true,
            ));
        }
    }

    let mut accounts = dedup_accounts(&settings.accounts);
    accounts.sort_by_key(|a| a.priority);
    for acc in accounts
        .iter()
        .filter(|a| a.enabled && !a.id.trim().is_empty())
    {
        let acc_id = acc.id.trim();
        let mut models: Vec<String> = acc
            .enabled_models
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if models.is_empty() {
            if let Some(m) = acc
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                models.push(m.to_string());
            }
        }
        let provider = provider_display(&canonical_provider(&acc.provider));
        for m in models {
            let id = if m.starts_with(&format!("{acc_id}:")) {
                m.clone()
            } else {
                format!("{acc_id}:{m}")
            };
            let label = pretty_model_label(&m);
            push(entry(
                id.clone(),
                label,
                provider.clone(),
                Some(acc_id.to_string()),
                is_default(&id),
            ));
        }
    }

    let mut combos_seen: HashSet<String> = HashSet::new();
    for combo in &settings.routing.combos {
        let name = combo.name.trim();
        if name.is_empty() || !combos_seen.insert(name.to_string()) {
            continue;
        }
        push(entry(
            name.to_string(),
            name.to_string(),
            "Combo".to_string(),
            None,
            is_default(name),
        ));
    }

    (out, default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zerith_core::settings::AccountEntry;

    fn settings_with_accounts() -> Settings {
        let mut s = Settings::default();
        s.routing.main_model = Some("claude:claude-opus-5-5".into());
        s.accounts = vec![
            AccountEntry {
                id: "claude".into(),
                provider: "anthropic".into(),
                auth: AuthModeSettings::Oauth,
                default_model: Some("claude-opus-5-5".into()),
                enabled_models: vec!["claude-opus-5-5".into(), "claude-sonnet-5-5".into()],
                priority: 0,
                ..AccountEntry::default()
            },
            AccountEntry {
                id: "deepseek".into(),
                provider: "deepseek".into(),
                default_model: Some("deepseek-chat".into()),
                priority: 1,
                ..AccountEntry::default()
            },
            AccountEntry {
                id: "desligada".into(),
                provider: "openai".into(),
                default_model: Some("gpt-5.4".into()),
                enabled: false,
                priority: 2,
                ..AccountEntry::default()
            },
        ];
        s.routing.combos = vec![zerith_core::settings::ComboEntry {
            name: "combo-fast".into(),
            models: vec!["deepseek:deepseek-chat".into()],
            subagent_model: None,
            ..Default::default()
        }];
        s
    }

    #[test]
    fn models_put_the_default_first_and_cover_accounts_combos() {
        let s = settings_with_accounts();
        let (models, default) = build_models(&s);
        assert_eq!(default.as_deref(), Some("claude:claude-opus-5-5"));
        assert_eq!(models[0].id, "claude:claude-opus-5-5");
        assert_eq!(models[0].label, "Claude Opus 5.5");
        assert_eq!(models[0].provider, "Anthropic");
        assert_eq!(models[0].account_id.as_deref(), Some("claude"));
        assert!(models[0].is_default);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "claude:claude-opus-5-5",
                "claude:claude-sonnet-5-5",
                "deepseek:deepseek-chat",
                "combo-fast"
            ]
        );
        // Every non-default entry has the flag false; the default id may repeat.
        assert!(models.iter().skip(1).all(|m| !m.is_default));
        let sonnet = &models[1];
        assert_eq!(sonnet.label, "Claude Sonnet 5.5");
        assert_eq!(sonnet.account_id.as_deref(), Some("claude"));
        let combo = models.last().unwrap();
        assert_eq!(combo.provider, "Combo");
        assert_eq!(combo.account_id, None);
        // Disabled accounts are not offered.
        assert!(!ids.iter().any(|id| id.starts_with("desligada")));
    }

    #[test]
    fn models_handle_whitelists_and_duplicate_default_entries() {
        let mut s = settings_with_accounts();
        // Default is the bare account model, not listed in the account whitelist:
        // the default appears first and again as the account entry.
        s.routing.main_model = Some("claude-opus-5-5".into());
        s.accounts[0].enabled_models = vec!["claude-sonnet-5-5".into()];
        let (models, default) = build_models(&s);
        assert_eq!(default.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(models[0].id, "claude-opus-5-5");
        assert_eq!(models[0].label, "Claude Opus 5.5");
        assert_eq!(models[0].provider, "Anthropic");
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "claude-opus-5-5",
                "claude:claude-sonnet-5-5",
                "deepseek:deepseek-chat",
                "combo-fast"
            ]
        );
        assert!(models[0].is_default);
    }

    #[test]
    fn models_fall_back_to_the_routing_combo_and_can_be_empty() {
        let mut s = Settings::default();
        let (models, default) = build_models(&s);
        assert!(models.is_empty());
        assert_eq!(default, None);

        s.routing.main_model = Some("combo-fast".into());
        s.routing.combos = vec![zerith_core::settings::ComboEntry {
            name: "combo-fast".into(),
            models: vec!["x".into()],
            subagent_model: None,
            ..Default::default()
        }];
        let (models, default) = build_models(&s);
        assert_eq!(default.as_deref(), Some("combo-fast"));
        assert_eq!(
            models.len(),
            1,
            "default e combo com o mesmo id não duplicam: {models:?}"
        );
        assert_eq!(models[0].id, "combo-fast");
        assert_eq!(models[0].label, "combo-fast");
        assert_eq!(models[0].provider, "Combo");
        assert!(models[0].is_default);
    }

    #[test]
    fn provider_and_label_helpers() {
        assert_eq!(pretty_model_label("claude-opus-5-5"), "Claude Opus 5.5");
        assert_eq!(
            pretty_model_label("claude-haiku-4-5-20251001"),
            "Claude Haiku 4.5 20251001"
        );
        assert_eq!(pretty_model_label("gpt-5.4-mini"), "GPT 5.4 Mini");
        assert_eq!(pretty_model_label("deepseek-chat"), "DeepSeek Chat");
        assert_eq!(
            pretty_model_label("gemini-3.1-pro-preview"),
            "Gemini 3.1 Pro Preview"
        );
        assert_eq!(pretty_model_label("qwen3:8b"), "qwen3:8b");
        assert_eq!(
            pretty_model_label("openrouter/anthropic/claude-opus-4.7"),
            "Claude Opus 4.7"
        );
        assert_eq!(pretty_model_label(""), "");
        assert_eq!(provider_display("anthropic"), "Anthropic");
        assert_eq!(provider_display("openai"), "OpenAI");
        assert_eq!(provider_display("openrouter"), "OpenRouter");
        assert_eq!(provider_display("desconhecido"), "Desconhecido");
    }

    #[test]
    fn provider_for_model_resolves_accounts_and_bare_names() {
        let s = settings_with_accounts();
        assert_eq!(
            provider_for_model(&s, "claude:claude-opus-5-5").as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            provider_for_model(&s, "deepseek:deepseek-chat").as_deref(),
            Some("deepseek")
        );
        assert_eq!(
            provider_for_model(&s, "openai/gpt-5.4").as_deref(),
            Some("openai")
        );
        assert_eq!(
            provider_for_model(&s, "claude-sonnet-4-6").as_deref(),
            Some("anthropic")
        );
        assert_eq!(provider_for_model(&s, "gpt-5.4").as_deref(), Some("openai"));
    }

    #[test]
    fn default_model_prefers_routing_then_settings_then_first_enabled_account() {
        let mut s = Settings::default();
        assert_eq!(default_model(&s), None);
        s.model = Some("deepseek-chat".into());
        assert_eq!(default_model(&s).as_deref(), Some("deepseek-chat"));
        s.accounts = settings_with_accounts().accounts;
        s.model = None;
        // accounts[0] is enabled with default_model claude-opus-5-5
        assert_eq!(default_model(&s).as_deref(), Some("claude:claude-opus-5-5"));
        s.routing.main_model = Some("deepseek:deepseek-chat".into());
        assert_eq!(default_model(&s).as_deref(), Some("deepseek:deepseek-chat"));
    }
}
