//! `GET /v1/routines`, `/v1/skills`, `/v1/skills/:name` and
//! `/v1/sessions/:id/insights`: the desktop's library and conversation
//! numbers, read-only. Free text is redacted before it leaves the PC.

use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use serde_json::{json, Value};

use zerith_core::{MediaSettings, Settings};
use zerith_sessions::Store;

use crate::extensions::redact_free_text;
use crate::hub::MobileHub;
use crate::types::ApiError;
use crate::util::truncate_chars;

const MAX_TEXT: usize = 16_000;

fn internal(what: &str, e: &dyn std::fmt::Display) -> ApiError {
    eprintln!("mobile: {what}: {e}");
    ApiError::new(500, "internal_error", format!("Não foi possível {what}."))
}

fn safe(text: &str) -> String {
    truncate_chars(&redact_free_text(text), MAX_TEXT)
}

pub fn routines_view(hub: &MobileHub) -> Value {
    let routines: Vec<Value> =
        zerith_runtime::routines::details(&hub.paths.root().join("routines"))
            .into_iter()
            .map(|r| {
                let params: Vec<Value> = r
                    .params
                    .iter()
                    .map(|(name, optional)| json!({"name": name, "optional": optional}))
                    .collect();
                json!({
                    "name": r.name,
                    "description": safe(&r.description),
                    "params": params,
                    "code": safe(&r.code),
                    "updatedAt": r.modified
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_millis() as u64),
                })
            })
            .collect();
    json!({"routines": routines})
}

struct SkillEntry {
    name: String,
    description: String,
    enabled: bool,
    source: &'static str,
    dir: PathBuf,
}

/// Library skills plus the ones enabled plugins bring, sorted by name.
fn skill_entries(hub: &MobileHub) -> Vec<SkillEntry> {
    let root = hub.paths.root();
    let mut out = Vec::new();
    let skills = root.join("skills");
    if let Ok(manifest) = zerith_skills::Library::open(&skills).and_then(|l| l.manifest()) {
        out.extend(manifest.skills.into_iter().map(|s| SkillEntry {
            dir: skills.join(&s.dir),
            enabled: s.status == zerith_skills::Status::Enabled,
            source: if s.source.starts_with("agent") {
                "agent"
            } else {
                "user"
            },
            name: s.name,
            description: s.description,
        }));
    }
    if let Ok(c) =
        zerith_plugins::Library::open(&root.join("plugins")).and_then(|l| l.contributions())
    {
        for (_, dir) in c.skills {
            let Ok(text) = std::fs::read_to_string(dir.join("SKILL.md")) else {
                continue;
            };
            if let Ok((fm, _)) = zerith_skills::parse(&text) {
                out.push(SkillEntry {
                    name: fm.name,
                    description: fm.description,
                    enabled: true,
                    source: "plugin",
                    dir,
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    out
}

fn skill_json(s: &SkillEntry) -> Value {
    json!({
        "name": s.name,
        "description": safe(&s.description),
        "enabled": s.enabled,
        "source": s.source,
    })
}

pub fn skills_view(hub: &MobileHub) -> Value {
    let skills: Vec<Value> = skill_entries(hub).iter().map(skill_json).collect();
    json!({"skills": skills})
}

/// Only names that are in the list: the request never becomes a path.
pub fn skill_detail(hub: &MobileHub, name: &str) -> Result<Value, ApiError> {
    let entry = skill_entries(hub)
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| ApiError::not_found("Skill não encontrada."))?;
    let text = std::fs::read_to_string(entry.dir.join("SKILL.md"))
        .map_err(|e| internal("ler a skill", &e))?;
    let body =
        zerith_skills::parse(&text).map_or_else(|_| text.clone(), |(_, body)| body.to_string());
    let mut out = skill_json(&entry);
    out["body"] = Value::String(safe(&body));
    Ok(out)
}

/// Tokens, context and cost of one conversation.
pub fn session_insights(
    hub: &MobileHub,
    store: &Store,
    settings: &Settings,
    id: &str,
    model: Option<&str>,
) -> Result<Value, ApiError> {
    let usage = store
        .session_usage(id)
        .map_err(|e| internal("somar o uso", &e))?;
    let used = store
        .last_prompt_tokens(id)
        .map_err(|e| internal("ler o contexto", &e))?;
    let window = model.and_then(zerith_providers::models::context_window);
    let rows = store
        .usage_cost_rows(0, Some(id))
        .map_err(|e| internal("ler o custo", &e))?;
    let cost = if rows.is_empty() {
        Value::Null
    } else {
        let table = zerith_providers::pricing::load(&MediaSettings::catalog_dir(&hub.paths));
        let total = zerith_runtime::cost::total(&table, settings, &rows);
        if table.is_empty() || total.is_unknown() {
            Value::Null
        } else {
            json!({"billed": total.billed_usd, "subscription": total.subscription_usd})
        }
    };
    Ok(json!({
        "usage": usage,
        "context": {"used": used, "window": window},
        "cost": cost,
    }))
}
