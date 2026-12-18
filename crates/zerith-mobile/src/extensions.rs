//! Read-only extensions of the mobile backend (`docs/mobile-extensions.md`):
//! `GET /v1/inventory`, `GET /v1/memory`, `GET /v1/usage`.
//!
//! Nothing here writes inventory, memory, usage or settings. The security
//! rules are the point of this module:
//!
//! - Inventory: `secret_ref`, `default_secret_ref`, `enable_secret_ref`,
//!   `snmp_community_ref`, `identity_file` and `fallback_access` never leave
//!   the process; vault values are never even read (only entry *names* are
//!   listed to answer `credentialConfigured`), and `description`/`lastDetail`
//!   go through [`zerith_security::redact`] plus credential-phrase redaction
//!   before being truncated (600 / 200 chars).
//! - Memory: fact/page texts go through [`zerith_security::redact`].
//! - Usage: only aggregate counters and account/model identifiers; prompts,
//!   responses, keys and `lastError` are never mapped into the response.
//! - Errors are readable and never echo filesystem paths or file contents.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{json, Value};
use zerith_core::settings::{AccountEntry, AuthMode as SettingsAuthMode};
use zerith_core::Settings;
use zerith_memory::{MemoryBackend, Scope, SqliteMemory};
use zerith_providers::oauth::{OAuthError, Quota};
use zerith_providers::OAuthTool;
use zerith_sessions::{Store, UsageSummary};
use zerith_tools::network::{
    load_client_profiles, load_device_states, load_inventory, ClientProfile, DeviceEntry,
    DeviceObservedState,
};

use crate::hub::MobileHub;
use crate::types::ApiError;
use crate::util::{ellipsize, now_ms};

/// `description` cap in `GET /v1/inventory`.
pub const DESCRIPTION_MAX_CHARS: usize = 600;
/// `lastDetail` cap in `GET /v1/inventory`.
pub const DETAIL_MAX_CHARS: usize = 200;
/// `GET /v1/memory` default and bounds for `limit`.
pub const MEMORY_LIMIT_DEFAULT: usize = 200;
pub const MEMORY_LIMIT_MIN: usize = 1;
pub const MEMORY_LIMIT_MAX: usize = 500;
/// `GET /v1/usage` default and bounds for `hours`.
pub const USAGE_HOURS_DEFAULT: usize = 24;
pub const USAGE_HOURS_MIN: usize = 1;
pub const USAGE_HOURS_MAX: usize = 720;

/// Parses an optional integer query parameter and enforces `min..=max`.
/// Absent -> `default`; non-integer or out of range -> `400 bad_request`.
pub fn parse_bounded_int(
    raw: Option<String>,
    name: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, ApiError> {
    match raw {
        None => Ok(default),
        Some(s) => {
            let trimmed = s.trim();
            let n: i64 = trimmed.parse().map_err(|_| {
                ApiError::bad_request(format!(
                    "{name} inválido: {s:?}; use um inteiro entre {min} e {max}."
                ))
            })?;
            if n < min as i64 || n > max as i64 {
                return Err(ApiError::bad_request(format!(
                    "{name} fora do intervalo: use um inteiro entre {min} e {max}."
                )));
            }
            Ok(n as usize)
        }
    }
}

// ---------------------------------------------------------------------------
// Inventory
// ---------------------------------------------------------------------------

/// Which vault entry names exist. Only names are listed; values are never read
/// here and the names never leave the process.
fn vault_names() -> HashSet<String> {
    match zerith_core::secrets::list_secrets() {
        Ok(names) => names
            .into_iter()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .collect(),
        Err(e) => {
            // Fail closed: no vault -> every credentialConfigured is false.
            eprintln!(
                "zerith mobile: inventário: cofre indisponível para conferir credenciais: {}",
                ellipsize(&zerith_security::redact(&e.to_string()), 160)
            );
            HashSet::new()
        }
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Credential keywords from the extensions contract: `senha|password|passwd|
/// secret|token|api_key|community` followed by `:`/`=`/`no cofre`.
const CREDENTIAL_KEYS: [&str; 7] = [
    "senha",
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "community",
];

/// Redacts one line from the first credential keyword that is followed by
/// `:` / `=` / `no cofre`: the keyword and everything after it on that line
/// become `[redacted]` (the text before it is kept as context).
fn redact_credential_line(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut cut: Option<usize> = None;
    'keys: for key in CREDENTIAL_KEYS {
        let mut from = 0usize;
        while let Some(rel) = lower[from..].find(key) {
            let start = from + rel;
            let end = start + key.len();
            let prev_ok = start == 0 || !is_word_byte(bytes[start - 1]);
            let next_ok = end >= bytes.len() || !is_word_byte(bytes[end]);
            if prev_ok && next_ok {
                let mut i = end;
                while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                    i += 1;
                }
                let separator = i < bytes.len() && matches!(bytes[i], b':' | b'=');
                // "no cofre" (possibly after spaces) marks the value as being
                // in the vault: the phrase and whatever follows it is hidden.
                let no_cofre = lower[i..].starts_with("no cofre");
                if separator || no_cofre {
                    cut = Some(cut.map_or(start, |c| c.min(start)));
                    break 'keys;
                }
            }
            from = end;
            if from >= lower.len() {
                break;
            }
        }
    }
    let Some(pos) = cut else {
        return line.to_string();
    };
    // Keep the prefix before the keyword as context, without dangling
    // separators. Everything from the keyword to the end of the line goes.
    let prefix = line[..pos]
        .trim_end()
        .trim_end_matches([',', ';', ':', '-', '–', '—', '(', '['])
        .trim_end();
    if prefix.is_empty() {
        "[redacted]".to_string()
    } else {
        format!("{prefix} [redacted]")
    }
}

/// Redacts free text that may leave the PC (inventory `description` /
/// `lastDetail`, memory fact/page texts): first the shared
/// [`zerith_security::redact`] (tokens, PEM, known vault values, password
/// heuristics), then the credential-phrase pass (`senha|password|passwd|
/// secret|token|api_key|community` followed by `:`/`=`/`no cofre`), line by
/// line: from the keyword to the end of that line becomes `[redacted]`.
pub fn redact_free_text(text: &str) -> String {
    let base = zerith_security::redact(text);
    base.split('\n')
        .map(redact_credential_line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Inventory-facing name of [`redact_free_text`].
pub fn redact_inventory_text(text: &str) -> String {
    redact_free_text(text)
}

/// Memory-facing name of [`redact_free_text`].
pub fn redact_memory_text(text: &str) -> String {
    redact_free_text(text)
}

/// Trims, redacts and caps a free-text field. `None` when empty/blank.
pub fn sanitize_inventory_text(raw: &str, max_chars: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let redacted = redact_inventory_text(trimmed);
    let out = ellipsize(&redacted, max_chars);
    let out = out.trim();
    (!out.is_empty()).then(|| out.to_string())
}

fn trim_opt(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Whether a vault entry exists for this device or is inherited from its
/// client's default credential. Only booleans leave this function.
fn device_has_credential(
    dev: &DeviceEntry,
    client: Option<&ClientProfile>,
    vault: &HashSet<String>,
) -> bool {
    if vault.is_empty() {
        return false;
    }
    let candidates = [
        dev.secret_ref.as_deref(),
        dev.enable_secret_ref.as_deref(),
        client.and_then(|c| c.secret_ref.as_deref()),
    ];
    candidates
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .any(|name| vault.contains(name))
}

/// Plain inputs of [`inventory_document`] (always the real loaders' results in
/// production; fabricated in unit tests).
pub struct InventoryInputs<'a> {
    pub devices: &'a [DeviceEntry],
    pub clients: &'a [ClientProfile],
    pub states: &'a BTreeMap<String, DeviceObservedState>,
    pub vault_names: &'a HashSet<String>,
}

struct Row {
    group_key: Option<String>,
    group_label: Option<String>,
    online_first: bool,
    name_lower: String,
    name_raw: String,
    id: String,
    reachable: Option<bool>,
    value: Value,
}

fn group_sort_key(key: &Option<String>) -> (bool, String) {
    // Clients A→Z (case-insensitive); devices without a client last.
    (key.is_none(), key.clone().unwrap_or_default())
}

/// Builds the `GET /v1/inventory` document from the real loaders' outputs.
///
/// Output fields are an explicit allowlist: only the contract's fields are
/// serialized from [`DeviceEntry`]/[`DeviceObservedState`]. In particular
/// `secret_ref`, `enable_secret_ref`, `snmp_community_ref`, `identity_file`,
/// `fallback_access`, `vpn`, serial settings and the vault entry names are
/// never touched by the builder.
pub fn inventory_document(inputs: InventoryInputs<'_>, generated_at: i64) -> Value {
    let clients_by_name: HashMap<String, &ClientProfile> = inputs
        .clients
        .iter()
        .map(|c| (c.name.trim().to_ascii_lowercase(), c))
        .collect();

    let mut rows: Vec<Row> = Vec::with_capacity(inputs.devices.len());
    for dev in inputs.devices {
        let name = dev.name.trim().to_string();
        let raw_client = trim_opt(dev.client.as_deref().unwrap_or(""));
        let profile = raw_client
            .as_deref()
            .and_then(|c| clients_by_name.get(&c.to_ascii_lowercase()).copied());
        // The client label follows the profile's spelling when there is one;
        // grouping is case-insensitive either way.
        let client_label: Option<String> = match (&raw_client, profile) {
            (Some(_), Some(p)) => trim_opt(&p.name),
            _ => raw_client.clone(),
        };
        let group_key = client_label.as_deref().map(str::to_ascii_lowercase);
        let id = format!("{}/{}", client_label.as_deref().unwrap_or("_"), name);

        let state = inputs.states.get(&dev.composite_key());
        let reachable = state.and_then(|s| s.last_reachable);
        let last_seen_at = state
            .and_then(|s| s.last_seen_at)
            .map(|secs| secs.saturating_mul(1000));
        let last_rtt_ms = state.and_then(|s| s.last_rtt_ms);
        let observed_hostname = state
            .and_then(|s| s.observed_hostname.as_deref())
            .and_then(|v| sanitize_inventory_text(v, 120));
        let detected_os = state
            .and_then(|s| s.detected_os.as_deref())
            .and_then(|v| sanitize_inventory_text(v, 120));
        let last_detail = state
            .and_then(|s| s.last_detail.as_deref())
            .and_then(|v| sanitize_inventory_text(v, DETAIL_MAX_CHARS));
        let description = dev
            .description
            .as_deref()
            .and_then(|v| sanitize_inventory_text(v, DESCRIPTION_MAX_CHARS));
        let credential_configured = device_has_credential(dev, profile, inputs.vault_names);

        let value = json!({
            "id": id,
            "name": name,
            "client": client_label,
            "site": trim_opt(dev.site.as_deref().unwrap_or("")),
            "host": dev.host.trim(),
            "port": dev.port,
            "user": dev.user.trim(),
            "vendor": dev.vendor.as_str(),
            "role": dev.role.as_str(),
            "transport": dev.transport.as_str(),
            "jumpHost": trim_opt(dev.jump_host.as_deref().unwrap_or("")),
            "tags": dev.tags.clone(),
            "description": description,
            "observedHostname": observed_hostname,
            "detectedOs": detected_os,
            "lastReachable": reachable,
            "lastSeenAt": last_seen_at,
            "lastRttMs": last_rtt_ms,
            "lastDetail": last_detail,
            "credentialConfigured": credential_configured,
        });
        rows.push(Row {
            group_key,
            group_label: client_label,
            online_first: reachable != Some(true),
            name_lower: name.to_ascii_lowercase(),
            name_raw: name,
            id,
            reachable,
            value,
        });
    }

    let total = rows.len();
    let online = rows.iter().filter(|r| r.reachable == Some(true)).count();
    let offline = rows.iter().filter(|r| r.reachable == Some(false)).count();
    let unknown = total - online - offline;

    // Groups: client A→Z with null last. Inside a group: online first, then
    // name (case-insensitive, tie-broken by the raw name and the stable id).
    rows.sort_by(|a, b| {
        group_sort_key(&a.group_key)
            .cmp(&group_sort_key(&b.group_key))
            .then_with(|| a.online_first.cmp(&b.online_first))
            .then_with(|| a.name_lower.cmp(&b.name_lower))
            .then_with(|| a.name_raw.cmp(&b.name_raw))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut groups: Vec<Value> = Vec::new();
    let mut iter = rows.into_iter().peekable();
    while let Some(first) = iter.next() {
        let key = first.group_key.clone();
        let label = first.group_label.clone();
        let mut devices = vec![first.value];
        let mut g_online = usize::from(first.reachable == Some(true));
        let mut g_offline = usize::from(first.reachable == Some(false));
        while iter.peek().is_some_and(|r| r.group_key == key) {
            let row = iter.next().expect("peeked");
            if row.reachable == Some(true) {
                g_online += 1;
            } else if row.reachable == Some(false) {
                g_offline += 1;
            }
            devices.push(row.value);
        }
        let g_total = devices.len();
        groups.push(json!({
            "client": label,
            "total": g_total,
            "online": g_online,
            "offline": g_offline,
            "unknown": g_total - g_online - g_offline,
            "devices": devices,
        }));
    }

    json!({
        "generatedAt": generated_at,
        "summary": {
            "total": total,
            "clients": groups.len(),
            "online": online,
            "offline": offline,
            "unknown": unknown,
        },
        "clients": groups,
    })
}

/// `GET /v1/inventory`: reads the real inventory (`<root>/inventory.toml` +
/// `<workspace>/.zerith/inventory.toml`) and the passive states
/// (`<root>/inventory_state.json`). Read errors become a generic
/// `500 internal_error`; the loader's raw message (which contains paths and
/// may quote file content) only goes to the local log, redacted.
pub fn inventory_view(hub: &MobileHub) -> Result<Value, ApiError> {
    let root = hub.paths.root();
    let workspace = hub.default_workspace.as_path();
    let load_error = |what: &str, raw: String| -> ApiError {
        eprintln!(
            "zerith mobile: inventário: falha lendo {what}: {}",
            ellipsize(&zerith_security::redact(&raw), 240)
        );
        ApiError::new(
            500,
            "internal_error",
            format!(
                "Não foi possível ler o inventário ({what}). Verifique o inventory.toml global e o da pasta do projeto."
            ),
        )
    };
    let clients =
        load_client_profiles(workspace, Some(root)).map_err(|e| load_error("clientes", e))?;
    let devices =
        load_inventory(workspace, Some(root)).map_err(|e| load_error("dispositivos", e))?;
    let states = load_device_states(root);
    let vault = vault_names();
    Ok(inventory_document(
        InventoryInputs {
            devices: &devices,
            clients: &clients,
            states: &states,
            vault_names: &vault,
        },
        now_ms(),
    ))
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

fn memory_error(what: &str, raw: &dyn std::fmt::Display) -> ApiError {
    eprintln!(
        "zerith mobile: memória: falha ao {what}: {}",
        ellipsize(&zerith_security::redact(&raw.to_string()), 240)
    );
    ApiError::new(
        500,
        "internal_error",
        format!("Não foi possível ler a memória ({what})."),
    )
}

/// `GET /v1/memory?limit=200`: facts and pages of every scope (`Scope::all()`,
/// the same scope the desktop memory screen uses), read-only.
///
/// - Facts come from `MemoryBackend::export` (non-deleted rows, superseded
///   ones included and flagged with `superseded: true`), ordered by
///   `updatedAt` desc, `id` desc; `limit` keeps the newest `limit` facts.
/// - Pages come from `SqliteMemory::list_pages`, ordered by `updatedAt` desc
///   (id desc as tie-break).
/// - `counts` is the number of items returned in each array.
/// - Fact/page texts pass through `zerith_security::redact`.
pub fn memory_view(hub: &MobileHub, limit: usize) -> Result<Value, ApiError> {
    let db = hub.paths.db();
    if !db.is_file() {
        return Err(ApiError::new(
            500,
            "internal_error",
            "Banco de memória não encontrado neste computador.",
        ));
    }
    let memory = SqliteMemory::open(&db).map_err(|e| memory_error("abrir o banco", &e))?;
    let paused = memory
        .is_paused()
        .map_err(|e| memory_error("verificar se está pausada", &e))?;
    let scope = Scope::all();
    let mut facts = memory
        .export(&scope)
        .map_err(|e| memory_error("ler os fatos", &e))?;
    let mut pages = memory
        .list_pages(&scope)
        .map_err(|e| memory_error("ler as páginas", &e))?;

    facts.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    facts.truncate(limit);
    pages.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.id.cmp(&a.id))
    });

    let fact_views: Vec<Value> = facts
        .iter()
        .map(|f| {
            json!({
                "id": f.id,
                "kind": f.kind.as_str(),
                "text": redact_memory_text(&f.text),
                "confidence": f.confidence.as_str(),
                "proofCount": f.proof_count,
                "source": f.source,
                "occurredAt": f.occurred_at,
                "createdAt": f.created_at,
                "updatedAt": f.updated_at,
                "superseded": f.superseded_by.is_some(),
            })
        })
        .collect();
    let page_views: Vec<Value> = pages
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "slug": p.slug,
                "title": redact_memory_text(&p.title),
                "content": redact_memory_text(&p.content),
                "updatedAt": p.updated_at,
                "dirty": p.dirty,
            })
        })
        .collect();

    Ok(json!({
        "scope": "all",
        "paused": paused,
        "facts": fact_views,
        "pages": page_views,
        "counts": {
            "facts": fact_views.len(),
            "pages": page_views.len(),
        },
    }))
}

/// `GET /v1/memory` with the raw `limit` query value (absent, non-integer or
/// out of `1..=500` handled here so the route table stays a one-liner).
pub fn memory_from_query(hub: &MobileHub, limit_raw: Option<String>) -> Result<Value, ApiError> {
    let limit = parse_bounded_int(
        limit_raw,
        "limit",
        MEMORY_LIMIT_DEFAULT,
        MEMORY_LIMIT_MIN,
        MEMORY_LIMIT_MAX,
    )?;
    memory_view(hub, limit)
}

// ---------------------------------------------------------------------------
// Usage
// ---------------------------------------------------------------------------

/// Errors of `GET /v1/usage` are generic; details only reach the local log.
fn usage_error(what: &str, raw: &dyn std::fmt::Display) -> ApiError {
    eprintln!(
        "zerith mobile: uso: falha ao {what}: {}",
        ellipsize(&zerith_security::redact(&raw.to_string()), 240)
    );
    ApiError::new(
        500,
        "internal_error",
        format!("Não foi possível ler os registros de uso ({what})."),
    )
}

fn empty_usage(hours: u32, generated_at: i64) -> Value {
    usage_json(&UsageSummary::default(), hours, generated_at)
}

/// Maps [`UsageSummary`] to the contract's `GET /v1/usage` document. Only the
/// allowlisted aggregate fields are copied: `lastError` is deliberately
/// dropped and prompts/responses/keys never exist in `UsageSummary`.
pub fn usage_json(summary: &UsageSummary, hours: u32, generated_at: i64) -> Value {
    let mut accounts: Vec<(u64, String, Value)> = summary
        .accounts
        .iter()
        // An account with no records in the window (the summary also lists
        // accounts that only appear outside it, with zero counters) is not
        // "usage": leave it out so an empty window really has empty arrays.
        .filter(|a| a.requests > 0 || a.prompt_tokens > 0 || a.completion_tokens > 0)
        .map(|a| {
            let total = a.prompt_tokens.saturating_add(a.completion_tokens);
            (
                total,
                a.account_id.clone(),
                json!({
                    "accountId": a.account_id,
                    "provider": a.provider,
                    "promptTokens": a.prompt_tokens,
                    "completionTokens": a.completion_tokens,
                    "totalTokens": total,
                    "cacheReadTokens": a.cache_read_tokens,
                    "cacheWriteTokens": a.cache_write_tokens,
                    "savedTokens": a.saved_tokens,
                    "requests": a.requests,
                    "lastModel": a.last_model,
                    "lastUsedAt": a.last_used_at,
                    // Mesma informação de cooldown/limite, em ms; `lastError`
                    // nunca é exposto.
                    "rateLimits": a.rate_limits,
                    "cooldownUntil": a.cooldown_until.max(0),
                }),
            )
        })
        .collect();
    accounts.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let accounts: Vec<Value> = accounts.into_iter().map(|(_, _, v)| v).collect();

    let mut models: Vec<(u64, String, String, String, Value)> = summary
        .models
        .iter()
        .map(|m| {
            let total = m.prompt_tokens.saturating_add(m.completion_tokens);
            (
                total,
                m.model.clone(),
                m.provider.clone(),
                m.role_kind.clone(),
                json!({
                    "model": m.model,
                    "provider": m.provider,
                    "roleKind": m.role_kind,
                    "promptTokens": m.prompt_tokens,
                    "completionTokens": m.completion_tokens,
                    "totalTokens": total,
                    "cacheReadTokens": m.cache_read_tokens,
                    "cacheWriteTokens": m.cache_write_tokens,
                    "savedTokens": m.saved_tokens,
                    "requests": m.requests,
                }),
            )
        })
        .collect();
    models.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    let models: Vec<Value> = models.into_iter().map(|(_, _, _, _, v)| v).collect();

    let prompt = summary.total_prompt_tokens;
    let completion = summary.total_completion_tokens;
    json!({
        "hours": hours,
        "generatedAt": generated_at,
        "totals": {
            "promptTokens": prompt,
            "completionTokens": completion,
            "totalTokens": prompt.saturating_add(completion),
            "cacheReadTokens": summary.total_cache_read_tokens,
            "cacheWriteTokens": summary.total_cache_write_tokens,
            "savedTokens": summary.total_saved_tokens,
            "requests": summary.total_requests,
        },
        "activeAccount": summary.active_account,
        "activeModel": summary.active_model,
        "accounts": accounts,
        "models": models,
    })
}

/// `GET /v1/usage?hours=24`: aggregates `usage_records` of the same
/// `zerith.db` through `Store::usage_summary(hours)`.
///
/// A window without usage answers `200` with empty arrays and zero totals. If
/// the database file does not exist yet, that is also "no usage" (and no file
/// is created by a read); a database that exists but cannot be read is
/// `500 internal_error`.
pub fn usage_view(hub: &MobileHub, hours: u32) -> Result<Value, ApiError> {
    let generated_at = now_ms();
    let db = hub.paths.db();
    if !db.is_file() {
        return Ok(empty_usage(hours, generated_at));
    }
    let store = Store::open(&db).map_err(|e| usage_error("abrir o banco", &e))?;
    let summary = store
        .usage_summary(hours)
        .map_err(|e| usage_error("agregar a janela", &e))?;
    Ok(usage_json(&summary, hours, generated_at))
}

/// `GET /v1/usage` with the raw `hours` query value (absent, non-integer or
/// out of `1..=720` handled here).
pub fn usage_from_query(hub: &MobileHub, hours_raw: Option<String>) -> Result<Value, ApiError> {
    let hours = parse_bounded_int(
        hours_raw,
        "hours",
        USAGE_HOURS_DEFAULT,
        USAGE_HOURS_MIN,
        USAGE_HOURS_MAX,
    )?;
    usage_view(hub, hours as u32)
}

fn dedup_enabled_accounts(accounts: &[AccountEntry]) -> Vec<AccountEntry> {
    let mut seen = HashSet::new();
    let mut rev = Vec::new();
    for acc in accounts.iter().rev() {
        if !acc.id.is_empty() && seen.insert(acc.id.clone()) {
            rev.push(acc.clone());
        }
    }
    rev.reverse();
    rev.retain(|a| a.enabled);
    rev.sort_by_key(|a| a.priority);
    rev
}

fn fetch_oauth_account_quota(
    account_id: &str,
    store: Option<&Store>,
) -> std::result::Result<Quota, String> {
    if let Ok(Some(c)) =
        zerith_core::secrets::load_oauth(&zerith_core::secrets::Configured, account_id)
    {
        if c.tool == OAuthTool::Antigravity {
            return Ok(Quota::default());
        }
        if c.tool == OAuthTool::Muse {
            return zerith_runtime::muse_plan_quota(account_id, &c, store);
        }
    }
    let cred = zerith_runtime::fresh_oauth(account_id)?;
    match zerith_providers::oauth::fetch_quota_for(&cred) {
        Ok(q) => Ok(q),
        Err(OAuthError::LoginLost) => {
            let refreshed = zerith_runtime::force_refresh_oauth(account_id)?;
            zerith_providers::oauth::fetch_quota_for(&refreshed)
                .map_err(|e| zerith_security::redact(&e.to_string()))
        }
        Err(e) => Err(zerith_security::redact(&e.to_string())),
    }
}

type QuotaFetchFn<'a> = &'a dyn Fn(&str, Option<&Store>) -> std::result::Result<Quota, String>;

fn quota_entry_for_account(
    acc: &AccountEntry,
    store: Option<&Store>,
    now: i64,
    fetch: QuotaFetchFn<'_>,
) -> Option<Value> {
    let cooldown_until = store
        .and_then(|s| {
            s.account_window_stats(&acc.id, acc.window_hours.max(1))
                .ok()
        })
        .map(|s| s.cooldown_until.max(0))
        .unwrap_or(0);
    let active_cooldown = if cooldown_until > now {
        cooldown_until
    } else {
        0
    };

    if acc.auth == SettingsAuthMode::Oauth {
        let is_antigravity = acc.oauth_tool.as_deref() == Some("antigravity")
            || acc.provider.eq_ignore_ascii_case("antigravity");
        if is_antigravity {
            return None;
        }
        let tool = acc
            .oauth_tool
            .clone()
            .unwrap_or_else(|| acc.provider.clone());
        return Some(match fetch(&acc.id, store) {
            Ok(q) => {
                let buckets: Vec<Value> = q
                    .buckets
                    .into_iter()
                    .map(|b| {
                        json!({
                            "group": b.group,
                            "label": b.label,
                            "utilization": b.window.utilization,
                            "resetsAt": b.window.resets_at,
                            "resetsAtEpoch": b.window.resets_at_epoch,
                        })
                    })
                    .collect();
                json!({
                    "id": acc.id,
                    "label": acc.label,
                    "provider": acc.provider,
                    "auth": "oauth",
                    "tool": tool,
                    "email": q.email,
                    "plan": q.plan,
                    "rateLimited": q.rate_limited,
                    "rateLimitNotice": q.rate_limit_notice,
                    "cooldownUntil": active_cooldown,
                    "buckets": buckets,
                })
            }
            Err(err) => json!({
                "id": acc.id,
                "label": acc.label,
                "provider": acc.provider,
                "auth": "oauth",
                "tool": tool,
                "email": Value::Null,
                "plan": Value::Null,
                "rateLimited": false,
                "rateLimitNotice": Value::Null,
                "cooldownUntil": active_cooldown,
                "buckets": [],
                "error": ellipsize(&zerith_security::redact(&err), 200),
            }),
        });
    }

    if acc.quota_tokens.is_some() || active_cooldown > 0 {
        return Some(json!({
            "id": acc.id,
            "label": acc.label,
            "provider": acc.provider,
            "auth": "apikey",
            "quotaTokens": acc.quota_tokens,
            "windowHours": acc.window_hours,
            "cooldownUntil": active_cooldown,
            "buckets": [],
        }));
    }
    None
}

/// `GET /v1/quotas`: live plan quotas for configured OAuth subscriptions plus
/// API-key accounts that carry a local cap or active cooldown. Never exposes
/// tokens, refresh tokens, or secret references.
pub fn quotas(hub: &MobileHub) -> Result<Value, ApiError> {
    let generated_at = now_ms();
    let settings = Settings::load(&hub.paths, Some(&hub.default_workspace)).settings;
    let accounts = dedup_enabled_accounts(&settings.accounts);
    let db = hub.paths.db();
    let store = if db.is_file() {
        Store::open(&db).ok()
    } else {
        None
    };
    let entries: Vec<Value> = accounts
        .iter()
        .filter_map(|acc| {
            quota_entry_for_account(
                acc,
                store.as_ref(),
                generated_at,
                &fetch_oauth_account_quota,
            )
        })
        .collect();
    Ok(json!({
        "generatedAt": generated_at,
        "accounts": entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_ints_are_validated_and_defaulted() {
        assert_eq!(parse_bounded_int(None, "limit", 200, 1, 500), Ok(200));
        assert_eq!(
            parse_bounded_int(Some("1".into()), "limit", 200, 1, 500),
            Ok(1)
        );
        assert_eq!(
            parse_bounded_int(Some(" 500 ".into()), "limit", 200, 1, 500),
            Ok(500)
        );
        for bad in ["0", "501", "-1", "abc", "", "1.5"] {
            let e = parse_bounded_int(Some(bad.into()), "limit", 200, 1, 500).unwrap_err();
            assert_eq!(e.status, 400);
            assert_eq!(e.code, "bad_request");
        }
        assert_eq!(parse_bounded_int(None, "hours", 24, 1, 720), Ok(24));
        assert_eq!(
            parse_bounded_int(Some("720".into()), "hours", 24, 1, 720),
            Ok(720)
        );
        assert!(parse_bounded_int(Some("721".into()), "hours", 24, 1, 720).is_err());
        assert!(parse_bounded_int(Some("0".into()), "hours", 24, 1, 720).is_err());
    }

    #[test]
    fn credential_phrases_are_redacted_but_ordinary_text_survives() {
        // Keywords followed by ':' or '='.
        for (raw, forbidden) in [
            ("Roteador da borda senha: SuperSenha123", "SuperSenha123"),
            ("password = hunter2", "hunter2"),
            ("passwd:abacaxi", "abacaxi"),
            ("secret=topSecretValue", "topSecretValue"),
            ("token: tok_live_987654", "tok_live_987654"),
            ("api_key=sk-abc123", "sk-abc123"),
            ("community: comunidadeSecreta", "comunidadeSecreta"),
            ("SNMP community = publicXYZ", "publicXYZ"),
            ("Senha : Maiuscula123", "Maiuscula123"),
        ] {
            let out = redact_inventory_text(raw);
            assert!(!out.contains(forbidden), "{raw:?} -> {out:?}");
            assert!(out.contains("[redacted]"), "{raw:?} -> {out:?}");
        }
        // Keyword followed by "no cofre" (any case).
        for raw in [
            "senha no cofre do cliente",
            "Password no cofre",
            "community no cofre (net_x)",
            "token  no cofre",
        ] {
            let out = redact_inventory_text(raw);
            assert_eq!(out, "[redacted]", "{raw:?} -> {out:?}");
        }
        // Ordinary prose is preserved.
        for raw in [
            "Borda principal do cliente Alfa",
            "Link de 1 Gbps com failover",
            "tokenização de cartões não se aplica",
            "secretaria do cliente",
            "Rede wifi aberta para visitantes",
            "Contato: netops@example.com",
        ] {
            assert_eq!(
                redact_inventory_text(raw),
                raw,
                "texto comum foi alterado: {raw:?}"
            );
        }
        // Text before the keyword stays as context; everything after goes.
        assert_eq!(
            redact_inventory_text("Borda principal; senha: segredo123"),
            "Borda principal [redacted]"
        );
        // Multi-line: only the offending lines are cut.
        let multi = "Borda principal\nsenha: SuperSenha123\nContato: netops@example.com";
        assert_eq!(
            redact_inventory_text(multi),
            "Borda principal\n[redacted]\nContato: netops@example.com"
        );
        // A keyword split by a newline does not hide the next line.
        let split = "senha\nvalor comum";
        assert_eq!(redact_inventory_text(split), split);
    }

    #[test]
    fn sanitize_trims_redacts_and_caps() {
        assert_eq!(sanitize_inventory_text("   ", 600), None);
        assert_eq!(
            sanitize_inventory_text("  oi  ", 600).as_deref(),
            Some("oi")
        );
        let long = format!("{} password: SegredoFinal123", "texto comum ".repeat(70));
        let out = sanitize_inventory_text(&long, DESCRIPTION_MAX_CHARS).unwrap();
        assert!(
            out.chars().count() <= DESCRIPTION_MAX_CHARS,
            "len={}",
            out.chars().count()
        );
        assert!(!out.contains("SegredoFinal123"));
        assert!(out.ends_with('…'), "{out}");
        let hidden_detail = "net_connect falhou; community: comunidadeXYZ";
        let out = sanitize_inventory_text(hidden_detail, DETAIL_MAX_CHARS).unwrap();
        assert!(!out.contains("comunidadeXYZ"));
        assert!(out.chars().count() <= DETAIL_MAX_CHARS);
    }

    #[test]
    fn usage_json_never_exposes_last_error_and_sorts_by_total_tokens() {
        use zerith_sessions::{AccountWindowStats, ModelUsageStats};
        let summary = UsageSummary {
            accounts: vec![
                AccountWindowStats {
                    account_id: "pequena".into(),
                    provider: "p".into(),
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    total_tokens: 999, // deliberately inconsistent: totalTokens = prompt + completion
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    saved_rtk_tokens: 0,
                    saved_ponytail_tokens: 0,
                    saved_caveman_tokens: 0,
                    saved_tokens: 0,
                    requests: 1,
                    rate_limits: 2,
                    cooldown_until: 1780000000000,
                    last_error: Some("ERRO-SECRETO-NAO-EXPOR: prompt confidencial".into()),
                    last_model: Some("m-pequena".into()),
                    last_used_at: Some(10),
                },
                AccountWindowStats {
                    account_id: "grande".into(),
                    provider: "p".into(),
                    prompt_tokens: 100,
                    completion_tokens: 50,
                    total_tokens: 150,
                    cache_read_tokens: 7,
                    cache_write_tokens: 3,
                    saved_rtk_tokens: 0,
                    saved_ponytail_tokens: 0,
                    saved_caveman_tokens: 0,
                    saved_tokens: 9,
                    requests: 4,
                    rate_limits: 0,
                    cooldown_until: 0,
                    last_error: None,
                    last_model: Some("m-grande".into()),
                    last_used_at: Some(20),
                },
            ],
            models: vec![
                ModelUsageStats {
                    model: "m-pequena".into(),
                    provider: "p".into(),
                    role_kind: "main".into(),
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    total_tokens: 2,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    saved_rtk_tokens: 0,
                    saved_ponytail_tokens: 0,
                    saved_caveman_tokens: 0,
                    saved_tokens: 0,
                    requests: 1,
                },
                ModelUsageStats {
                    model: "m-grande".into(),
                    provider: "p".into(),
                    role_kind: "main".into(),
                    prompt_tokens: 100,
                    completion_tokens: 50,
                    total_tokens: 150,
                    cache_read_tokens: 7,
                    cache_write_tokens: 3,
                    saved_rtk_tokens: 0,
                    saved_ponytail_tokens: 0,
                    saved_caveman_tokens: 0,
                    saved_tokens: 9,
                    requests: 4,
                },
            ],
            total_prompt_tokens: 101,
            total_completion_tokens: 51,
            total_cache_read_tokens: 7,
            total_cache_write_tokens: 3,
            total_saved_rtk_tokens: 0,
            total_saved_ponytail_tokens: 0,
            total_saved_caveman_tokens: 0,
            total_saved_tokens: 9,
            total_requests: 5,
            active_account: Some("grande".into()),
            active_model: Some("m-grande".into()),
        };
        let v = usage_json(&summary, 24, 123);
        assert_eq!(v["hours"], 24);
        assert_eq!(v["generatedAt"], 123);
        assert_eq!(
            v["totals"],
            json!({"promptTokens": 101, "completionTokens": 51, "totalTokens": 152, "cacheReadTokens": 7, "cacheWriteTokens": 3, "savedTokens": 9, "requests": 5})
        );
        assert_eq!(v["activeAccount"], "grande");
        assert_eq!(v["activeModel"], "m-grande");
        let accounts = v["accounts"].as_array().unwrap();
        assert_eq!(accounts[0]["accountId"], "grande");
        assert_eq!(accounts[1]["accountId"], "pequena");
        assert_eq!(
            accounts[1]["totalTokens"], 2,
            "totalTokens = promptTokens + completionTokens"
        );
        assert_eq!(accounts[0]["rateLimits"], 0);
        assert_eq!(accounts[0]["cooldownUntil"], 0);
        assert_eq!(accounts[1]["cooldownUntil"], 1780000000000u64);
        let models = v["models"].as_array().unwrap();
        assert_eq!(models[0]["model"], "m-grande");
        assert_eq!(models[1]["model"], "m-pequena");
        assert_eq!(models[0]["roleKind"], "main");
        let text = v.to_string();
        assert!(!text.contains("ERRO-SECRETO"), "lastError vazou: {text}");
        assert!(!text.contains("prompt confidencial"));
        assert!(!text.contains("lastError"));
    }

    #[test]
    fn quotas_maps_oauth_and_apikey_accounts_without_secret_fields() {
        use zerith_providers::oauth::{QuotaBucket, QuotaWindow};

        let oauth_acc = AccountEntry {
            id: "claude-main".into(),
            provider: "anthropic".into(),
            auth: SettingsAuthMode::Oauth,
            oauth_tool: Some("claude-code".into()),
            label: Some("Claude Pro".into()),
            priority: 1,
            enabled: true,
            ..AccountEntry::default()
        };
        let api_acc = AccountEntry {
            id: "openrouter-main".into(),
            provider: "openrouter".into(),
            auth: SettingsAuthMode::ApiKey,
            api_key_ref: Some("secret_ref_should_never_leak".into()),
            quota_tokens: Some(1_000_000),
            window_hours: 24,
            priority: 2,
            enabled: true,
            ..AccountEntry::default()
        };
        let antig_acc = AccountEntry {
            id: "antig".into(),
            provider: "antigravity".into(),
            auth: SettingsAuthMode::Oauth,
            oauth_tool: Some("antigravity".into()),
            enabled: true,
            ..AccountEntry::default()
        };

        let q = Quota {
            email: Some("ops@example.com".into()),
            plan: Some("pro".into()),
            five_hour: None,
            seven_day: None,
            buckets: vec![QuotaBucket {
                group: "Janelas".into(),
                label: "Sessão (5 h)".into(),
                window: QuotaWindow {
                    utilization: 42.5,
                    resets_at: Some("2026-12-18T18:00:00Z".into()),
                    resets_at_epoch: None,
                },
            }],
            rate_limited: true,
            rate_limit_notice: Some("Limite atingido".into()),
        };

        let out_oauth = quota_entry_for_account(&oauth_acc, None, 1000, &|_, _| Ok(q.clone()))
            .expect("oauth entry");
        assert_eq!(out_oauth["id"], "claude-main");
        assert_eq!(out_oauth["auth"], "oauth");
        assert_eq!(out_oauth["rateLimited"], true);
        assert_eq!(out_oauth["buckets"][0]["utilization"], 42.5);

        let out_api = quota_entry_for_account(&api_acc, None, 1000, &|_, _| unreachable!())
            .expect("api entry");
        assert_eq!(out_api["auth"], "apikey");
        assert_eq!(out_api["quotaTokens"], 1_000_000);
        let serialized = json!([out_oauth, out_api]).to_string();
        assert!(!serialized.contains("secret_ref_should_never_leak"));
        assert!(!serialized.contains("access_token"));
        assert!(!serialized.contains("refresh_token"));

        assert!(quota_entry_for_account(&antig_acc, None, 1000, &|_, _| Ok(q.clone())).is_none());
    }

    #[test]
    fn inventory_document_groups_orders_filters_and_never_emits_forbidden_fields() {
        // Fabricated inputs: a device with every secret-bearing field set.
        let dev_toml = r#"
[[clients]]
name = "alfa"
user = "netops"
secret_ref = "net_client_alfa_REF"
jump_host = "jump.alfa.internal"
vpn = "wg-alfa"
snmp_community_ref = "net_client_alfa_snmp_REF"

[[devices]]
name = "borda"
client = "alfa"
site = "POP Centro"
host = "198.51.100.10"
port = 9090
user = "netops"
vendor = "mikrotik_router_os"
role = "border"
transport = "ssh"
secret_ref = "net_alfa_borda_REF"
enable_secret_ref = "net_alfa_borda_enable_REF"
snmp_community_ref = "net_alfa_borda_snmp_REF"
identity_file = "/home/netops/.ssh/id_ed25519_IDENTITY_REF"
jump_host = "jump.alfa.internal"
tags = ["alfa", "producao"]
description = "Borda principal; senha: SuperSenhaBorda123; token=tokenBordaXYZ"
fallback_access = [{ host = "10.99.99.99", label = "fallback-REF-999", user = "fallback_user_ref" }]

[[devices]]
name = "aaa-offline"
client = "Beta"
host = "10.0.0.5"
port = 22
user = "admin"
vendor = "cisco_ios"
role = "core"
transport = "ssh"
description = "Sem credencial no cofre"

[[devices]]
name = "zzz-online"
client = "Alfa"
host = "10.0.0.9"
port = 22
user = "admin"
vendor = "cisco_ios"
role = "access"
transport = "ssh"

[[devices]]
name = "solto"
host = "192.168.1.50"
port = 23
user = "admin"
vendor = "generic"
role = "lab"
transport = "telnet"
"#;
        let (clients, devices) = zerith_tools::network::parse_inventory_file(dev_toml).unwrap();
        let mut states = BTreeMap::new();
        states.insert(
            "alfa::borda".to_string(),
            DeviceObservedState {
                observed_hostname: Some("borda-pop".into()),
                detected_os: Some("RouterOS 7".into()),
                last_reachable: Some(true),
                last_seen_at: Some(1_797_219_594),
                last_rtt_ms: Some(12),
                last_detail: Some("net_connect (conectado); password=DetailSecret777".into()),
            },
        );
        states.insert(
            "beta::aaa-offline".to_string(),
            DeviceObservedState {
                last_reachable: Some(false),
                last_seen_at: Some(1_797_200_000),
                last_detail: Some("timeout".into()),
                ..DeviceObservedState::default()
            },
        );
        states.insert(
            "alfa::zzz-online".to_string(),
            DeviceObservedState {
                last_reachable: Some(true),
                last_seen_at: Some(1_797_219_600),
                last_detail: Some(format!(
                    "{} community: LastDetailCommunity",
                    "x".repeat(260)
                )),
                ..DeviceObservedState::default()
            },
        );
        let vault: HashSet<String> = ["net_alfa_borda_REF", "net_client_alfa_REF"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let doc = inventory_document(
            InventoryInputs {
                devices: &devices,
                clients: &clients,
                states: &states,
                vault_names: &vault,
            },
            1_797_544_000_000,
        );

        // Summary: alfa (2 online), Beta (1 offline), no client (1 unknown).
        assert_eq!(doc["generatedAt"], 1_797_544_000_000i64);
        assert_eq!(
            doc["summary"],
            json!({"total": 4, "clients": 3, "online": 2, "offline": 1, "unknown": 1})
        );
        let groups = doc["clients"].as_array().unwrap();
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0]["client"], "alfa");
        assert_eq!(groups[0]["total"], 2);
        assert_eq!(groups[0]["online"], 2);
        assert_eq!(groups[0]["offline"], 0);
        assert_eq!(groups[0]["unknown"], 0);
        assert_eq!(
            groups[1]["client"], "Beta",
            "clientes em ordem A→Z (case-insensitive)"
        );
        assert_eq!(groups[1]["total"], 1);
        assert_eq!(groups[1]["offline"], 1);
        assert_eq!(
            groups[2]["client"],
            Value::Null,
            "grupo sem cliente por último"
        );
        assert_eq!(groups[2]["total"], 1);
        assert_eq!(groups[2]["unknown"], 1);
        let names: Vec<&str> = groups[0]["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec!["borda", "zzz-online"],
            "empate de status: por nome"
        );

        let borda = &groups[0]["devices"][0];
        assert_eq!(borda["id"], "alfa/borda");
        assert_eq!(borda["client"], "alfa");
        assert_eq!(borda["site"], "POP Centro");
        assert_eq!(borda["host"], "198.51.100.10");
        assert_eq!(borda["port"], 9090);
        assert_eq!(borda["user"], "netops");
        assert_eq!(borda["vendor"], "mikrotik_router_os");
        assert_eq!(borda["role"], "border");
        assert_eq!(borda["transport"], "ssh");
        assert_eq!(borda["jumpHost"], "jump.alfa.internal");
        assert_eq!(borda["tags"], json!(["alfa", "producao"]));
        assert_eq!(borda["observedHostname"], "borda-pop");
        assert_eq!(borda["detectedOs"], "RouterOS 7");
        assert_eq!(borda["lastReachable"], true);
        assert_eq!(borda["lastSeenAt"], 1_797_219_594_000i64, "segundos -> ms");
        assert_eq!(borda["lastRttMs"], 12);
        assert_eq!(
            borda["credentialConfigured"], true,
            "secret_ref próprio existe no cofre"
        );
        let desc = borda["description"].as_str().unwrap();
        assert!(desc.starts_with("Borda principal "), "{desc}");
        assert!(desc.ends_with("[redacted]"), "{desc}");
        assert!(
            !desc.contains("SuperSenhaBorda123") && !desc.contains("tokenBordaXYZ"),
            "{desc}"
        );
        let detail = borda["lastDetail"].as_str().unwrap();
        assert!(detail.contains("net_connect (conectado)"), "{detail}");
        assert!(!detail.contains("DetailSecret777"), "{detail}");
        assert!(detail.ends_with("[redacted]"), "{detail}");

        // zzz-online: inherited client credential (no own secret_ref), long detail capped at 200.
        let zzz = &groups[0]["devices"][1];
        assert_eq!(
            zzz["id"], "alfa/zzz-online",
            "id usa o nome canônico do cliente (perfil)"
        );
        assert_eq!(zzz["client"], "alfa");
        assert_eq!(
            zzz["credentialConfigured"], true,
            "credencial herdada do cliente"
        );
        let zzz_detail = zzz["lastDetail"].as_str().unwrap();
        assert!(
            zzz_detail.chars().count() <= DETAIL_MAX_CHARS,
            "len={}",
            zzz_detail.chars().count()
        );
        assert!(!zzz_detail.contains("LastDetailCommunity"), "{zzz_detail}");
        assert!(zzz["description"].is_null());

        // aaa-offline (cliente Beta): no vault entry anywhere -> credentialConfigured
        // false; offline state; the client has no default credential to inherit.
        let aaa = &groups[1]["devices"][0];
        assert_eq!(aaa["id"], "Beta/aaa-offline");
        assert_eq!(aaa["lastReachable"], false);
        assert_eq!(aaa["lastSeenAt"], 1_797_200_000_000i64);
        assert_eq!(aaa["credentialConfigured"], false);
        assert!(aaa["lastRttMs"].is_null());
        assert_eq!(aaa["description"], "Sem credencial no cofre");
        assert_eq!(aaa["lastDetail"], "timeout");

        // No-client device: id "_/solto", client null, unknown state.
        let solto = &groups[2]["devices"][0];
        assert_eq!(solto["id"], "_/solto");
        assert_eq!(solto["client"], Value::Null);
        assert!(solto["lastReachable"].is_null());
        assert!(solto["lastSeenAt"].is_null());
        assert!(solto["lastDetail"].is_null());
        assert_eq!(solto["credentialConfigured"], false);

        // Nothing sensitive anywhere in the serialized document.
        let text = doc.to_string();
        for forbidden in [
            "secret_ref",
            "secretRef",
            "default_secret_ref",
            "defaultSecretRef",
            "enable_secret_ref",
            "enableSecretRef",
            "snmp_community_ref",
            "snmpCommunityRef",
            "identity_file",
            "identityFile",
            "fallback_access",
            "fallbackAccess",
            "net_client_alfa_REF",
            "net_alfa_borda_REF",
            "net_alfa_borda_enable_REF",
            "net_alfa_borda_snmp_REF",
            "net_client_alfa_snmp_REF",
            "net_alfa_borda",
            "IDEDENTITY_REF",
            "IDENTITY_REF",
            "fallback-REF-999",
            "10.99.99.99",
            "fallback_user_ref",
            "SuperSenhaBorda123",
            "tokenBordaXYZ",
            "DetailSecret777",
            "LastDetailCommunity",
            "wg-alfa",
            "ref_secret",
            "vault",
        ] {
            assert!(
                !text.contains(forbidden),
                "inventário vazou {forbidden:?}: {text}"
            );
        }
    }
}
