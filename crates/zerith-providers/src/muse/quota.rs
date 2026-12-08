//! Muse plan usage. muse.ai has no quota endpoint that any reference found:
//! the numbers only exist in the Settings dialog ("Usage": plan, weekly limit
//! and its reset day, "Additional tokens"). This module reads that dialog's
//! text, which [`super::cdp`] scrapes from a real browser, and turns it into
//! Zerith's [`Quota`].
//!
//! The parser is a port of `MuseEngine._parse_quota` from
//! Alishahryar1/muse2api `engine.py` (MIT), English and Chinese labels
//! included, with its offline fixtures as tests. Hand-written instead of
//! regex: the patterns are short, and NFKC is only needed for the full-width
//! forms the dialog uses.

use crate::oauth::{Quota, QuotaBucket, QuotaWindow};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// What the Usage section says. `found` is true only when the weekly
/// percentage was read: a plan label alone is not a quota read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MuseUsage {
    #[serde(default)]
    pub found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_used_pct: Option<f64>,
    /// As the dialog says it: "Sep 30", "10月30日".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_reset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_used_pct: Option<f64>,
    /// "2B tokens left", "剩餘 20 億個憑證".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_left: Option<String>,
    #[serde(default)]
    pub extra_never_expires: bool,
    /// The Usage section only (profile and language excluded), for tests and
    /// debugging. Never persisted.
    #[serde(skip)]
    pub raw: String,
}

/// NFKC for what the dialog uses: full-width ASCII (`１２．７５％`, `（`),
/// the ideographic space and no-break spaces.
fn normalize(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' | '\u{00A0}' | '\u{202F}' | '\u{2007}' => ' ',
            other => other,
        })
        .collect()
}

fn is_plan(line: &str) -> bool {
    for suffix in ["計劃", "计划", "方案"] {
        if let Some(p) = line.strip_suffix(suffix) {
            if (1..=60).contains(&p.chars().count()) {
                return true;
            }
        }
    }
    let lower = line.to_ascii_lowercase();
    if let Some(p) = lower.strip_suffix("plan") {
        let trimmed = p.trim_end();
        if trimmed.len() < p.len() && !trimmed.is_empty() && trimmed.chars().count() <= 60 {
            return true;
        }
    }
    false
}

fn starts_with_any<'a>(s: &'a str, opts: &[&str]) -> Option<&'a str> {
    opts.iter().find_map(|o| s.strip_prefix(o))
}

/// `Weekly limit resets? on (.+)` (any case), or the Chinese
/// `每週上限會於 X 重設` family.
fn weekly_reset(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    if let Some(i) = lower.find("weekly limit reset") {
        let mut at = i + "weekly limit reset".len();
        if lower[at..].starts_with('s') {
            at += 1;
        }
        if let Some(rest) = lower[at..].strip_prefix(" on ") {
            let start = line.len() - rest.len();
            let v = line[start..].trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    for (i, _) in line.char_indices() {
        let s = &line[i..];
        let Some(s) = starts_with_any(s, &["每週", "每周", "每星期", "週", "周"]) else {
            continue;
        };
        let Some(s) = starts_with_any(s, &["上限", "限額", "限额", "額度", "额度"])
        else {
            continue;
        };
        let s = starts_with_any(s, &["會", "会", "將", "将"]).unwrap_or(s);
        let Some(s) = starts_with_any(s, &["於", "于", "在"]) else {
            continue;
        };
        let end = ["重設", "重置"].iter().filter_map(|m| s.find(m)).min();
        if let Some(end) = end {
            let v = s[..end].trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn is_extra_header(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    for w in ["additional", "extra"] {
        if let Some(rest) = lower.strip_prefix(w) {
            let t = rest.trim_start();
            if t.len() < rest.len() && t.starts_with("tokens") {
                return true;
            }
        }
    }
    let Some(s) = starts_with_any(line, &["額外", "额外"]) else {
        return false;
    };
    let s = s.strip_prefix('的').unwrap_or(s);
    starts_with_any(
        s,
        &[
            "符元", "符記", "代幣", "代币", "令牌", "憑證", "凭证", "tokens",
        ],
    )
    .is_some()
}

/// Digits with an optional fraction at the front of `s`: `(value, bytes)`.
fn number(s: &str) -> Option<(f64, usize)> {
    let int = s.bytes().take_while(u8::is_ascii_digit).count();
    if int == 0 {
        return None;
    }
    let mut end = int;
    if s[end..].starts_with('.') {
        let frac = s[end + 1..].bytes().take_while(u8::is_ascii_digit).count();
        if frac > 0 {
            end += 1 + frac;
        }
    }
    s[..end].parse().ok().map(|v| (v, end))
}

fn skip_ws(s: &str) -> &str {
    s.trim_start()
}

/// `N% used`, `N% 已用` or `已(使)用 N%`, 0..=100. Like the regex it ports, the
/// leftmost match decides: `101% used` is out of range, not `01%`.
fn percentage(line: &str) -> Option<f64> {
    let first = line.char_indices().find_map(|(i, _)| {
        let (v, n) = number(&line[i..])?;
        let rest = skip_ws(&line[i + n..]).strip_prefix('%')?;
        let rest = skip_ws(rest);
        let lower = rest.to_ascii_lowercase();
        let used = lower.strip_prefix("used").is_some_and(|after| {
            after
                .chars()
                .next()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
        });
        (used || starts_with_any(rest, &["已用", "已使用"]).is_some()).then_some(v)
    });
    let v = first.or_else(|| {
        line.char_indices().find_map(|(i, _)| {
            let rest = starts_with_any(&line[i..], &["已用", "已使用"])?;
            let rest = skip_ws(rest);
            let (v, n) = number(rest)?;
            skip_ws(&rest[n..]).starts_with('%').then_some(v)
        })
    })?;
    (0.0..=100.0).contains(&v).then_some(v)
}

/// Parses the Settings dialog text.
pub fn parse_usage(text: &str) -> MuseUsage {
    let normalized = normalize(text);
    let all: Vec<&str> = normalized
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = all
        .iter()
        .position(|l| matches!(l.to_lowercase().as_str(), "usage" | "用量" | "使用量"))
        .map_or(0, |i| i + 1);
    let lines = &all[start..];
    let end = lines
        .iter()
        .position(|l| matches!(l.to_lowercase().as_str(), "language" | "语言" | "語言"))
        .unwrap_or(lines.len());
    let lines = &lines[..end];
    let mut out = MuseUsage {
        raw: lines
            .iter()
            .take(40)
            .copied()
            .collect::<Vec<_>>()
            .join("\n"),
        ..Default::default()
    };
    out.plan = lines.iter().find(|l| is_plan(l)).map(|l| l.to_string());
    out.weekly_reset = lines.iter().find_map(|l| weekly_reset(l));
    let extra_at = lines
        .iter()
        .position(|l| is_extra_header(l))
        .unwrap_or(lines.len());
    out.weekly_used_pct = lines[..extra_at].iter().find_map(|l| percentage(l));
    if let Some((v, line)) = lines[extra_at..]
        .iter()
        .find_map(|l| percentage(l).map(|v| (v, *l)))
    {
        out.extra_used_pct = Some(v);
        if let (Some(a), Some(b)) = (line.find('('), line.find(')')) {
            if b > a + 1 {
                let left = line[a + 1..b].trim();
                if !left.is_empty() {
                    out.extra_left = Some(left.to_string());
                }
            }
        }
    }
    let joined = lines.join("\n");
    out.extra_never_expires = joined.to_ascii_lowercase().contains("never expires")
        || joined.contains("永不過期")
        || joined.contains("永不过期");
    out.found = out.weekly_used_pct.is_some();
    out
}

// --- dates ---------------------------------------------------------------------

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_year(days: i64) -> i64 {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    yoe + era * 400 + i64::from(m <= 2)
}

/// "Sep 30", "September 30", "Oct 1, 2026", "10月30日" → `(month, day)`.
fn month_day(text: &str) -> Option<(u32, u32, Option<i64>)> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let t = text.trim().trim_end_matches(['.', '。']);
    if let Some((m, rest)) = t.split_once('月') {
        let m: u32 = m.trim().parse().ok()?;
        let d: u32 = rest
            .trim()
            .trim_end_matches(['日', '号', '號'])
            .trim()
            .parse()
            .ok()?;
        return ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some((m, d, None));
    }
    let lower = t.to_ascii_lowercase();
    let mut words = lower
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|w| !w.is_empty());
    let first = words.next()?;
    let m = MONTHS.iter().position(|p| first.starts_with(p))? as u32 + 1;
    let d: u32 = words
        .next()?
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .parse()
        .ok()?;
    // Only a plausible year: a long digit run from the page would overflow
    // the day arithmetic below.
    let y = words
        .next()
        .and_then(|w| w.parse::<i64>().ok())
        .filter(|y| (2000..=2200).contains(y));
    (1..=31).contains(&d).then_some((m, d, y))
}

/// The reset day as Unix seconds, midnight UTC (the dialog gives no time):
/// this year's date, or next year's when it has already passed.
pub fn reset_epoch(text: &str, now: i64) -> Option<i64> {
    let (m, d, year) = month_day(text)?;
    let today = now.div_euclid(86_400);
    let y = year.unwrap_or_else(|| civil_year(today));
    let mut days = days_from_civil(y, m, d);
    if year.is_none() && days < today - 1 {
        days = days_from_civil(y + 1, m, d);
    }
    Some(days * 86_400)
}

fn rfc3339(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let y = civil_year(days);
    // month/day again from the year start, cheap and exact
    let mut m = 1;
    while m < 12 && days_from_civil(y, m + 1, 1) <= days {
        m += 1;
    }
    let d = days - days_from_civil(y, m, 1) + 1;
    format!("{y:04}-{m:02}-{d:02}T00:00:00Z")
}

// --- Zerith's quota ------------------------------------------------------------

impl MuseUsage {
    /// Weekly limit gone and no extra tokens to fall back on.
    pub fn exhausted(&self) -> bool {
        let weekly = self.weekly_used_pct.is_some_and(|p| p >= 100.0);
        let extra_left = self.extra_used_pct.is_some_and(|p| p < 100.0);
        weekly && !extra_left
    }

    pub fn to_quota(&self, now: i64) -> Quota {
        let reset = self
            .weekly_reset
            .as_deref()
            .and_then(|t| reset_epoch(t, now));
        let mut q = Quota {
            plan: self.plan.clone(),
            ..Default::default()
        };
        if let Some(p) = self.weekly_used_pct {
            let w = QuotaWindow {
                utilization: p,
                resets_at: reset.map(rfc3339),
                resets_at_epoch: reset,
            };
            q.buckets.push(QuotaBucket {
                group: "Janelas".into(),
                label: "Semanal".into(),
                window: w.clone(),
            });
            q.seven_day = Some(w);
        }
        if let Some(p) = self.extra_used_pct {
            let mut label = String::from("Tokens extras");
            match (&self.extra_left, self.extra_never_expires) {
                (Some(left), true) => label.push_str(&format!(" · {left} · não expiram")),
                (Some(left), false) => label.push_str(&format!(" · {left}")),
                (None, true) => label.push_str(" · não expiram"),
                (None, false) => {}
            }
            q.buckets.push(QuotaBucket {
                group: "Extras".into(),
                label,
                window: QuotaWindow {
                    utilization: p,
                    resets_at: None,
                    resets_at_epoch: None,
                },
            });
        }
        q
    }

    /// How long an exhausted account sits out: until the weekly reset when
    /// the dialog gave one, else an hour (the gateway caps cooldowns at 1 h
    /// anyway and asks again after that).
    pub fn retry_after_ms(&self, now: i64) -> u64 {
        self.weekly_reset
            .as_deref()
            .and_then(|t| reset_epoch(t, now))
            .map(|r| ((r - now).max(60) as u64) * 1000)
            .unwrap_or(3_600_000)
    }
}

// --- cache ---------------------------------------------------------------------

/// Reading the dialog takes a browser and ~10 s, so a read is cached per
/// account (memory, plus a small file without secrets) for this long.
pub const CACHE_TTL_SECS: i64 = 15 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cached {
    pub fetched_at: i64,
    pub usage: MuseUsage,
}

static CACHE: Mutex<Option<HashMap<String, Cached>>> = Mutex::new(None);

fn cache_file() -> PathBuf {
    super::state_dir().join("muse-quota.json")
}

fn with_cache<T>(f: impl FnOnce(&mut HashMap<String, Cached>) -> T) -> T {
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(|| {
        std::fs::read_to_string(cache_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    });
    f(map)
}

pub fn cached(key: &str) -> Option<Cached> {
    with_cache(|m| m.get(key).cloned())
}

pub fn store(key: &str, usage: &MuseUsage, now: i64) {
    with_cache(|m| {
        m.insert(
            key.to_string(),
            Cached {
                fetched_at: now,
                usage: usage.clone(),
            },
        );
        let path = cache_file();
        super::merge_shared_map(&path, m, |a, b| a.fetched_at > b.fetched_at);
        super::write_shared_map(&path, m);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixtures from muse2api `tests/test_quota_localization.py` (MIT).

    #[test]
    fn traditional_chinese_dialog() {
        let text = "設定\n一般\nMeta 帳戶\n用量\n免費計劃\n每星期上限會於 10月30日重設\n已用 7%\n額外的符元\n永不過期\n已使用 0%（剩餘 20\u{a0}億個憑證）\n升級\n語言\n外觀";
        let u = parse_usage(text);
        assert!(u.found);
        assert_eq!(u.plan.as_deref(), Some("免費計劃"));
        assert_eq!(u.weekly_reset.as_deref(), Some("10月30日"));
        assert_eq!(u.weekly_used_pct, Some(7.0));
        assert_eq!(u.extra_used_pct, Some(0.0));
        assert!(u.extra_never_expires);
        assert_eq!(u.extra_left.as_deref(), Some("剩餘 20 億個憑證"));
        assert!(!u.raw.contains("Meta 帳戶") && !u.raw.contains("語言"));
    }

    #[test]
    fn english_dialog() {
        let u = parse_usage("Settings\nGeneral\nUsage\nFree plan\nWeekly limit resets on Sep 30\n1% used\nAdditional tokens\nNever expires\n0% used (2B tokens left)\nLanguage");
        assert!(u.found);
        assert_eq!(u.plan.as_deref(), Some("Free plan"));
        assert_eq!(u.weekly_reset.as_deref(), Some("Sep 30"));
        assert_eq!(u.weekly_used_pct, Some(1.0));
        assert_eq!(u.extra_used_pct, Some(0.0));
        assert!(u.extra_never_expires);
        assert_eq!(u.extra_left.as_deref(), Some("2B tokens left"));
    }

    #[test]
    fn simplified_chinese_dialog() {
        let u = parse_usage("设置\n用量\n免费计划\n每周上限将于 10月22日重置\n已使用 12.5%\n额外令牌\n永不过期\n已使用 0%（剩余 20 亿令牌）\n语言");
        assert!(u.found);
        assert_eq!(u.plan.as_deref(), Some("免费计划"));
        assert_eq!(u.weekly_reset.as_deref(), Some("10月22日"));
        assert_eq!(u.weekly_used_pct, Some(12.5));
        assert_eq!(u.extra_left.as_deref(), Some("剩余 20 亿令牌"));
    }

    #[test]
    fn percentages_zero_decimal_full_width_and_bounds() {
        for t in ["0% used", "已用 0%", "已使用 0%", "已用 ０％"] {
            let u = parse_usage(t);
            assert!(u.found, "{t}");
            assert_eq!(u.weekly_used_pct, Some(0.0), "{t}");
        }
        for t in ["12.75% used", "已用 12.75%", "已使用 １２．７５％"] {
            assert_eq!(parse_usage(t).weekly_used_pct, Some(12.75), "{t}");
        }
        assert!(!parse_usage("101% used").found);
        assert_eq!(parse_usage("100% used").weekly_used_pct, Some(100.0));
        // "used" must be a word
        assert!(!parse_usage("5% usedx").found);
    }

    #[test]
    fn a_plan_alone_or_extra_alone_is_not_a_weekly_read() {
        for plan in ["Free plan", "免費計劃", "免费计划", "免費方案"] {
            let u = parse_usage(plan);
            assert!(!u.found);
            assert_eq!(u.plan.as_deref(), Some(plan));
            assert!(u.weekly_used_pct.is_none());
        }
        for t in [
            "Usage\nFree plan\nAdditional tokens\nNever expires\n0% used (2B tokens left)",
            "用量\n免費計劃\n額外的符元\n永不過期\n已使用 0%（剩餘 20 億個憑證）",
            "用量\n免费计划\n额外令牌\n永不过期\n已使用 20%（剩余 10 亿令牌）",
            "Usage\nExtra tokens\n7.5% used (10 tokens left)",
        ] {
            let u = parse_usage(t);
            assert!(!u.found, "{t}");
            assert!(u.weekly_used_pct.is_none());
            assert!(u.extra_used_pct.is_some(), "{t}");
        }
        for t in ["", "Settings\nGeneral", "Upgrade\n100% discount"] {
            assert!(!parse_usage(t).found, "{t}");
        }
    }

    #[test]
    fn profile_and_language_sections_are_ignored() {
        let u = parse_usage("Profile\n99% used\nUsage\nFree plan\n0% used\nLanguage\n88% used");
        assert_eq!(u.weekly_used_pct, Some(0.0));
        assert!(!u.raw.contains("99%") && !u.raw.contains("88%"));
    }

    #[test]
    fn the_quota_carries_plan_week_and_extra_bucket() {
        // 2026-09-01T00:00:00Z
        let now = days_from_civil(2026, 9, 1) * 86_400;
        let u = parse_usage("Usage\nFree plan\nWeekly limit resets on Sep 30\n42% used\nAdditional tokens\nNever expires\n10% used (2B tokens left)\nLanguage");
        let q = u.to_quota(now);
        assert_eq!(q.plan.as_deref(), Some("Free plan"));
        let w = q.seven_day.as_ref().unwrap();
        assert_eq!(w.utilization, 42.0);
        assert_eq!(w.resets_at.as_deref(), Some("2026-09-30T00:00:00Z"));
        assert_eq!(q.buckets.len(), 2);
        assert_eq!(q.buckets[0].label, "Semanal");
        assert_eq!(
            q.buckets[1].label,
            "Tokens extras · 2B tokens left · não expiram"
        );
        assert_eq!(q.buckets[1].window.utilization, 10.0);
        assert!(!u.exhausted());
        assert_eq!(u.retry_after_ms(now), 29 * 86_400 * 1000);
    }

    #[test]
    fn exhaustion_needs_the_week_gone_and_no_extra_tokens() {
        let gone = parse_usage("Usage\n100% used\nLanguage");
        assert!(gone.exhausted());
        let with_extra =
            parse_usage("Usage\n100% used\nAdditional tokens\n30% used (1B tokens left)");
        assert!(!with_extra.exhausted());
        let both = parse_usage("Usage\n100% used\nAdditional tokens\n100% used (0 tokens left)");
        assert!(both.exhausted());
        assert_eq!(gone.retry_after_ms(0), 3_600_000);
    }

    #[test]
    fn reset_days_roll_into_next_year_and_parse_chinese() {
        let dec = days_from_civil(2026, 12, 20) * 86_400;
        assert_eq!(
            reset_epoch("Jan 3", dec).map(rfc3339).as_deref(),
            Some("2027-01-03T00:00:00Z")
        );
        assert_eq!(
            reset_epoch("10月22日", days_from_civil(2026, 10, 1) * 86_400)
                .map(rfc3339)
                .as_deref(),
            Some("2026-10-22T00:00:00Z")
        );
        assert_eq!(
            reset_epoch("October 5, 2027", dec).map(rfc3339).as_deref(),
            Some("2027-10-05T00:00:00Z")
        );
        assert!(reset_epoch("soon", dec).is_none());
        assert_eq!(civil_year(days_from_civil(2024, 2, 29)), 2024);
    }
}
