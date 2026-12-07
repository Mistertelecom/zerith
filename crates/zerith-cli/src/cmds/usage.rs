//! `zerith usage`: per-account, per-model, token-saver and dollar-cost report.

use super::*;
use zerith_core::MediaSettings;
use zerith_providers::pricing::{self, PriceTable};
use zerith_runtime::cost::{self, Cost};
use zerith_sessions::UsageCostRow;

pub(super) fn parse_usage_hours(args: &[String]) -> Result<u32, String> {
    let mut hours = 24u32;
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--hours" {
            let raw = args
                .get(i + 1)
                .ok_or("--hours precisa de um número de horas (ex: 24 ou 0)")?;
            hours = raw
                .trim()
                .parse()
                .map_err(|_| format!("--hours inválido: {raw} (use um inteiro >= 0)"))?;
            i += 2;
        } else if let Some(raw) = a.strip_prefix("--hours=") {
            hours = raw
                .trim()
                .parse()
                .map_err(|_| format!("--hours inválido: {raw} (use um inteiro >= 0)"))?;
            i += 1;
        } else {
            return Err(format!("argumento desconhecido: {a}"));
        }
    }
    Ok(hours)
}

pub(super) fn pct_share(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (part as f64 * 100.0) / total as f64
    }
}

pub(super) fn format_limit_col(used: u64, limit: Option<u64>) -> String {
    match limit {
        Some(q) => format!("{used}/{q}"),
        None => used.to_string(),
    }
}

pub(super) fn account_status_and_remaining(
    enabled: bool,
    cooldown_until: i64,
    now: i64,
    used_tokens: u64,
    used_reqs: u64,
    quota_tokens: Option<u64>,
    quota_requests: Option<u64>,
) -> (String, String) {
    let tok_pct = quota_tokens.map(|q| {
        if q == 0 {
            0.0
        } else {
            (q.saturating_sub(used_tokens) as f64 * 100.0) / q as f64
        }
    });
    let req_pct = quota_requests.map(|q| {
        if q == 0 {
            0.0
        } else {
            (q.saturating_sub(used_reqs) as f64 * 100.0) / q as f64
        }
    });
    let remaining = match (tok_pct, req_pct) {
        (Some(t), Some(r)) => format!("{:.1}%", t.min(r)),
        (Some(t), None) => format!("{t:.1}%"),
        (None, Some(r)) => format!("{r:.1}%"),
        (None, None) => "-".to_string(),
    };

    let exhausted = quota_tokens.is_some_and(|q| used_tokens >= q)
        || quota_requests.is_some_and(|q| used_reqs >= q);
    let status = if !enabled {
        "desativada".to_string()
    } else if cooldown_until > now {
        let secs = (cooldown_until - now).saturating_add(999) / 1000;
        format!("cooldown {secs} s")
    } else if exhausted {
        "cota esgotada".to_string()
    } else {
        "ativa".to_string()
    };
    (status, remaining)
}

pub fn format_token_saver_savings(ts: &TokenSaverSettings, summary: &UsageSummary) -> String {
    let total = summary.total_saved_tokens;
    let rtk = summary.total_saved_rtk_tokens;
    let ponytail = summary.total_saved_ponytail_tokens;
    let caveman = summary.total_saved_caveman_tokens;
    let gross = summary
        .total_prompt_tokens
        .saturating_add(summary.total_completion_tokens)
        .saturating_add(total);
    let pct_bruto = if gross == 0 {
        0.0
    } else {
        (total as f64 * 100.0) / gross as f64
    };

    let rtk_tag = format!("[{}]:", if ts.rtk_enabled { "ativo" } else { "desligado" });
    let pt_tag = format!("[{}]:", ts.ponytail.as_str());
    let cv_tag = format!("[{}]:", ts.caveman.as_str());

    let mut out = String::new();
    out.push_str("Token Saver — Economia por Protocolo:\n");
    out.push_str(&format!(
        "  {:<32} {:<13} {:>8} tokens  ({:.1}% da economia)\n",
        "RTK (compressão de ferramentas)",
        rtk_tag,
        rtk,
        pct_share(rtk, total),
    ));
    out.push_str(&format!(
        "  {:<32} {:<13} {:>8} tokens  ({:.1}% da economia)\n",
        "Ponytail (lazy senior dev)",
        pt_tag,
        ponytail,
        pct_share(ponytail, total),
    ));
    out.push_str(&format!(
        "  {:<32} {:<13} {:>8} tokens  ({:.1}% da economia)\n",
        "Caveman (respostas concisas)",
        cv_tag,
        caveman,
        pct_share(caveman, total),
    ));
    out.push_str(&format!(
        "  Total economizado: {total} tokens (-{pct_bruto:.1}% sobre o consumo bruto)"
    ));
    out
}

pub fn format_usage_report(
    settings: &Settings,
    summary: &UsageSummary,
    hours: u32,
    now: i64,
) -> String {
    let mut out = String::new();
    let window_label = if hours == 0 {
        "todo histórico".to_string()
    } else {
        format!("últimas {hours}h")
    };
    match (&summary.active_account, &summary.active_model) {
        (Some(acc), Some(model)) => {
            out.push_str(&format!(
                "conta ativa: {acc}   modelo em uso: {model}   (janela: {window_label})\n\n"
            ));
        }
        _ => {
            out.push_str(&format!(
                "conta ativa: (nenhum registro ainda)   (janela: {window_label})\n\n"
            ));
        }
    }

    // Cross-reference configured accounts (preserving those with 0 usage) and DB stats.
    struct Row {
        id: String,
        provider: String,
        priority: String,
        status: String,
        tokens: String,
        reqs: String,
        remaining: String,
    }

    let configured = effective_accounts(settings);
    let mut configured_ids: HashSet<&str> = HashSet::with_capacity(configured.len());
    let mut rows: Vec<Row> = Vec::new();

    for acc in configured {
        let id = acc.id.trim();
        configured_ids.insert(id);
        let stats: Option<&AccountWindowStats> =
            summary.accounts.iter().find(|s| s.account_id == id);
        let used_tokens = stats.map_or(0, |s| s.total_tokens);
        let used_reqs = stats.map_or(0, |s| s.requests);
        let cooldown_until = stats.map_or(0, |s| s.cooldown_until);
        let provider = if !acc.provider.trim().is_empty() {
            acc.provider.trim().to_string()
        } else {
            stats
                .map(|s| s.provider.trim())
                .filter(|p| !p.is_empty())
                .unwrap_or("-")
                .to_string()
        };
        let (status, remaining) = account_status_and_remaining(
            acc.enabled,
            cooldown_until,
            now,
            used_tokens,
            used_reqs,
            acc.quota_tokens,
            acc.quota_requests,
        );
        let mut tokens = format_limit_col(used_tokens, acc.quota_tokens);
        if usage_is_estimated(&provider) {
            tokens.insert(0, '~');
        }
        rows.push(Row {
            id: id.to_string(),
            provider,
            priority: acc.priority.to_string(),
            status,
            tokens,
            reqs: format_limit_col(used_reqs, acc.quota_requests),
            remaining,
        });
    }

    for s in &summary.accounts {
        if configured_ids.contains(s.account_id.as_str()) {
            continue;
        }
        let provider = if s.provider.trim().is_empty() {
            "-".to_string()
        } else {
            s.provider.clone()
        };
        let (status, remaining) = account_status_and_remaining(
            true,
            s.cooldown_until,
            now,
            s.total_tokens,
            s.requests,
            None,
            None,
        );
        let tokens = if usage_is_estimated(&provider) {
            format!("~{}", s.total_tokens)
        } else {
            s.total_tokens.to_string()
        };
        rows.push(Row {
            id: s.account_id.clone(),
            provider,
            priority: "-".to_string(),
            status,
            tokens,
            reqs: s.requests.to_string(),
            remaining,
        });
    }
    let any_estimated = rows.iter().any(|r| r.tokens.starts_with('~'))
        || summary
            .models
            .iter()
            .any(|m| usage_is_estimated(&m.provider));

    out.push_str("Contas & Cotas:\n");
    if rows.is_empty() {
        out.push_str("  (nenhuma conta configurada ou registrada)\n\n");
    } else {
        out.push_str(&format!(
            "  {:<18} {:<12} {:>5}  {:<15} {:<19} {:<12} {:>8}\n",
            "id", "provider", "prio", "status", "tokens", "reqs", "restante"
        ));
        for r in &rows {
            out.push_str(&format!(
                "  {:<18} {:<12} {:>5}  {:<15} {:<19} {:<12} {:>8}\n",
                r.id, r.provider, r.priority, r.status, r.tokens, r.reqs, r.remaining
            ));
        }
        out.push('\n');
    }

    out.push_str("Modelos & Delegação:\n");
    if summary.models.is_empty() {
        out.push_str("  (nenhum modelo registrado nesta janela)\n\n");
    } else {
        out.push_str(&format!(
            "  {:<26} {:<12} {:<10} {:>6} {:>10} {:>10} {:>10}\n",
            "model", "provider", "role_kind", "reqs", "prompt", "completion", "total"
        ));
        for m in &summary.models {
            let est = if usage_is_estimated(&m.provider) {
                "~"
            } else {
                ""
            };
            out.push_str(&format!(
                "  {:<26} {:<12} {:<10} {:>6} {:>10} {:>10} {:>10}\n",
                m.model,
                m.provider,
                m.role_kind,
                m.requests,
                format!("{est}{}", m.prompt_tokens),
                format!("{est}{}", m.completion_tokens),
                format!("{est}{}", m.total_tokens)
            ));
        }
        out.push('\n');
    }
    if any_estimated {
        out.push_str(
            "  ~ = estimado pelo Zerith (o Muse não informa os tokens; ~4 caracteres por token)\n\n",
        );
    }

    out.push_str(&format_token_saver_savings(&settings.token_saver, summary));
    out
}

/// Providers whose token counts come from Zerith's estimate, not the API.
pub(super) fn usage_is_estimated(provider: &str) -> bool {
    zerith_providers::ProviderKind::parse(provider).usage_is_estimated()
}

/// The plan quota of the subscriptions the CLI reads itself (Muse: cached
/// for 15 min, past that a headless browser reads muse.ai's Settings).
pub fn format_plan_quotas(
    rows: &[(String, Result<zerith_providers::oauth::Quota, String>)],
) -> String {
    let mut out = String::from("Cotas do plano (Muse):\n");
    for (id, r) in rows {
        match r {
            Ok(q) => {
                out.push_str(&format!(
                    "  {id:<18} plano {}\n",
                    q.plan.as_deref().unwrap_or("?")
                ));
                if q.buckets.is_empty() {
                    out.push_str("    (a tela de uso não mostrou números)\n");
                }
                for b in &q.buckets {
                    let reset = b
                        .window
                        .resets_at
                        .as_deref()
                        .map(|r| format!("  renova {r}"))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "    {:<44} {:>5.1}% usado{reset}\n",
                        b.label, b.window.utilization
                    ));
                }
            }
            Err(e) => out.push_str(&format!("  {id:<18} cota indisponível: {e}\n")),
        }
    }
    out
}

/// Reads the plan of every Muse account and puts an exhausted one on
/// cooldown until its weekly reset.
fn muse_plan_quotas(
    settings: &Settings,
    store: &Store,
) -> Vec<(String, Result<zerith_providers::oauth::Quota, String>)> {
    let mut out = Vec::new();
    for acc in effective_accounts(settings) {
        if acc.auth != zerith_core::settings::AuthMode::Oauth
            || zerith_providers::ProviderKind::parse(&acc.provider)
                != zerith_providers::ProviderKind::Muse
        {
            continue;
        }
        let id = acc.id.trim().to_string();
        let cred = match zerith_core::secrets::load_oauth(&zerith_core::secrets::Configured, &id) {
            Ok(Some(c)) if c.tool == zerith_providers::OAuthTool::Muse => c,
            Ok(_) => {
                out.push((
                    id,
                    Err("sem login no cofre; rode `zerith login muse`".into()),
                ));
                continue;
            }
            Err(e) => {
                out.push((id, Err(e.to_string())));
                continue;
            }
        };
        let q = zerith_runtime::muse_plan_quota(&id, &cred, Some(store));
        out.push((id, q));
    }
    out
}

/// `US$ 0.1234`, `(US$ x assin.)` para assinatura, `+?` se há uso sem preço.
pub(super) fn fmt_cost(c: &Cost) -> String {
    if c.is_unknown() {
        return "desconhecido".into();
    }
    let mut out = String::new();
    if c.billed_usd > 0.0 || c.subscription_usd == 0.0 {
        out = format!("US$ {:.4}", c.billed_usd);
    }
    if c.subscription_usd > 0.0 {
        if !out.is_empty() {
            out.push_str(" + ");
        }
        out.push_str(&format!("(US$ {:.4} assin.)", c.subscription_usd));
    }
    if c.unknown_requests > 0 {
        out.push_str(" +?");
    }
    out
}

/// Custo por modelo, por dia, por sessão e total, com os preços públicos do
/// OpenRouter. Assinatura (OAuth) sai como equivalente na API, não cobrado.
pub fn format_cost_report(
    settings: &Settings,
    table: &PriceTable,
    rows: &[UsageCostRow],
) -> String {
    use std::collections::BTreeMap;
    let mut out = String::from("Custo (preços públicos do OpenRouter, US$):\n");
    if table.is_empty() {
        out.push_str(
            "  sem tabela de preços (sem rede e sem cópia em disco): custo desconhecido\n",
        );
        return out;
    }
    if rows.is_empty() {
        out.push_str("  (nenhum uso nesta janela)\n");
        return out;
    }
    let mut by_model: BTreeMap<&str, Cost> = BTreeMap::new();
    let mut by_day: BTreeMap<&str, Cost> = BTreeMap::new();
    let mut by_session: BTreeMap<&str, (String, Cost)> = BTreeMap::new();
    for r in rows {
        let c = cost::row_cost(table, settings, r);
        by_model.entry(&r.model).or_default().add(&c);
        by_day.entry(&r.day).or_default().add(&c);
        let sid = r.session_id.as_deref().unwrap_or("-");
        let title = r.session_title.clone().unwrap_or_default();
        by_session
            .entry(sid)
            .or_insert((title, Cost::default()))
            .1
            .add(&c);
    }
    let usd = |c: &Cost| c.billed_usd + c.subscription_usd;

    out.push_str("  por modelo:\n");
    let mut models: Vec<_> = by_model.into_iter().collect();
    models.sort_by(|a, b| usd(&b.1).total_cmp(&usd(&a.1)));
    for (m, c) in &models {
        let id = table
            .lookup(m)
            .map(|(id, _)| id)
            .unwrap_or_else(|| "sem preço".into());
        out.push_str(&format!("    {:<30} {:<32} {}\n", m, id, fmt_cost(c)));
    }
    out.push_str("  por dia:\n");
    for (d, c) in &by_day {
        out.push_str(&format!("    {d}  {}\n", fmt_cost(c)));
    }
    out.push_str("  por sessão (as 10 mais caras):\n");
    let mut sessions: Vec<_> = by_session.into_iter().collect();
    sessions.sort_by(|a, b| usd(&b.1 .1).total_cmp(&usd(&a.1 .1)));
    for (sid, (title, c)) in sessions.iter().take(10) {
        let short: String = sid.chars().take(8).collect();
        let title: String = title.chars().take(36).collect();
        out.push_str(&format!("    {short:<8}  {title:<36}  {}\n", fmt_cost(c)));
    }
    let total = cost::total(table, settings, rows);
    out.push_str(&format!("  total do período: {}\n", fmt_cost(&total)));
    if total.subscription_usd > 0.0 {
        out.push_str(
            "  assin. = equivalente na API do uso por assinatura: não é cobrado por token\n",
        );
    }
    let missing = cost::unpriced_models(table, rows);
    if !missing.is_empty() {
        out.push_str(&format!(
            "  +? = sem preço no catálogo, fora da soma: {}\n",
            missing.join(", ")
        ));
    }
    out
}

pub fn usage_cmd(paths: &Paths, args: &[String]) -> Res {
    let hours = parse_usage_hours(args)?;
    paths.ensure()?;
    let store = Store::open(paths.db())?;
    let settings = load_settings(paths);
    // before the summary: an exhausted plan shows up as a cooldown below
    let plans = muse_plan_quotas(&settings, &store);
    let summary = store.usage_summary(hours)?;
    if !plans.is_empty() {
        println!("{}", format_plan_quotas(&plans));
    }
    println!(
        "{}",
        format_usage_report(&settings, &summary, hours, now_ms())
    );
    let table = pricing::load(&MediaSettings::catalog_dir(paths));
    let rows = store.usage_cost_rows(hours, None)?;
    println!("\n{}", format_cost_report(&settings, &table, &rows));
    Ok(())
}

#[cfg(test)]
mod muse_tests {
    use super::*;
    use zerith_providers::oauth::{Quota, QuotaBucket, QuotaWindow};
    use zerith_sessions::NewUsageRecord;

    fn muse_quota() -> Quota {
        let weekly = QuotaWindow {
            utilization: 42.0,
            resets_at: Some("2026-12-10T00:00:00Z".into()),
            resets_at_epoch: Some(1_797_120_000),
        };
        Quota {
            plan: Some("Muse Plus".into()),
            seven_day: Some(weekly.clone()),
            buckets: vec![
                QuotaBucket {
                    group: "Janelas".into(),
                    label: "Semanal".into(),
                    window: weekly,
                },
                QuotaBucket {
                    group: "Extras".into(),
                    label: "Tokens extras · 2B tokens left · não expiram".into(),
                    window: QuotaWindow {
                        utilization: 10.0,
                        resets_at: None,
                        resets_at_epoch: None,
                    },
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn muse_tokens_are_marked_as_estimated_in_the_report() {
        let store = Store::open_in_memory().unwrap();
        store
            .record_usage(&NewUsageRecord {
                account_id: "muse".into(),
                provider: "muse".into(),
                model: "muse-spark".into(),
                role_kind: "main".into(),
                prompt_tokens: 900,
                completion_tokens: 100,
                status: "ok".into(),
                ..Default::default()
            })
            .unwrap();
        let settings = Settings {
            accounts: vec![AccountEntry {
                id: "muse".into(),
                provider: "muse".into(),
                auth: zerith_core::settings::AuthMode::Oauth,
                enabled: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let summary = store.usage_summary(24).unwrap();
        let report = format_usage_report(&settings, &summary, 24, now_ms());
        assert!(report.contains("~1000"), "{report}");
        assert!(report.contains("~900"), "{report}");
        assert!(report.contains("~ = estimado"), "{report}");
        // other providers keep exact numbers and no footnote
        let plain = format_usage_report(
            &Settings::default(),
            &Store::open_in_memory().unwrap().usage_summary(24).unwrap(),
            24,
            now_ms(),
        );
        assert!(!plain.contains("estimado"), "{plain}");
    }

    #[test]
    fn the_plan_section_shows_plan_week_and_extra_tokens() {
        let out = format_plan_quotas(&[
            ("muse".into(), Ok(muse_quota())),
            ("muse-2".into(), Err("sem login no cofre".into())),
        ]);
        assert!(out.contains("plano Muse Plus"), "{out}");
        assert!(out.contains("Semanal"), "{out}");
        assert!(
            out.contains("42.0% usado  renova 2026-12-10T00:00:00Z"),
            "{out}"
        );
        assert!(out.contains("2B tokens left"), "{out}");
        assert!(out.contains("10.0% usado"), "{out}");
        assert!(out.contains("muse-2"), "{out}");
        assert!(out.contains("cota indisponível: sem login"), "{out}");
    }

    #[test]
    fn the_accounts_list_note_uses_the_cached_read_only() {
        let note = super::super::accounts::format_muse_plan_note(
            Some((muse_quota(), 1_000)),
            1_000 + 5 * 60,
        );
        assert!(
            note.contains("plano Muse Plus semanal 42%, extras 10%"),
            "{note}"
        );
        assert!(note.contains("lido há 5 min"), "{note}");
        assert!(note.contains("tokens estimados"), "{note}");
        let unread = super::super::accounts::format_muse_plan_note(None, 0);
        assert!(unread.contains("ainda não lido"), "{unread}");
    }
}

#[cfg(test)]
mod cost_tests {
    use super::*;

    #[test]
    fn cost_report_splits_model_day_session_and_marks_subscription() {
        let settings = Settings {
            accounts: vec![AccountEntry {
                id: "claude-assinatura".into(),
                provider: "anthropic".into(),
                auth: zerith_core::settings::AuthMode::Oauth,
                ..Default::default()
            }],
            ..Default::default()
        };
        let table = PriceTable::from_json(&serde_json::json!({"data": [
            {"id": "anthropic/claude-opus-5.5", "pricing": {"prompt": "0.000004", "completion": "0.00002"}},
            {"id": "deepseek/deepseek-chat", "pricing": {"prompt": "0.0000003", "completion": "0.0000012"}}
        ]}));
        let row = |acc: &str, model: &str, day: &str, sid: &str| UsageCostRow {
            day: day.into(),
            session_id: Some(sid.into()),
            session_title: Some("título".into()),
            account_id: acc.into(),
            provider: "x".into(),
            model: model.into(),
            prompt_tokens: 1_000_000,
            completion_tokens: 0,
            requests: 1,
            ..UsageCostRow::default()
        };
        let rows = [
            row(
                "claude-assinatura",
                "claude-opus-5-5",
                "2026-11-23",
                "aaaaaaaa1",
            ),
            row("deepseek", "deepseek-chat", "2026-11-24", "bbbbbbbb2"),
            row("ollama", "llama-local", "2026-11-24", "bbbbbbbb2"),
        ];
        let r = format_cost_report(&settings, &table, &rows);
        assert!(r.contains("anthropic/claude-opus-5.5"), "{r}");
        assert!(r.contains("(US$ 4.0000 assin.)"), "{r}");
        assert!(r.contains("2026-11-24  US$ 0.3000 +?"), "{r}");
        assert!(
            r.contains("total do período: US$ 0.3000 + (US$ 4.0000 assin.) +?"),
            "{r}"
        );
        assert!(r.contains("llama-local"), "{r}");
        assert!(r.contains("não é cobrado"), "{r}");
        let empty = format_cost_report(&settings, &PriceTable::default(), &rows);
        assert!(empty.contains("custo desconhecido"), "{empty}");
    }
}
