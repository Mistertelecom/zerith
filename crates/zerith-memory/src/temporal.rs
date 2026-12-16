//! Deterministic PT-BR / EN temporal window extraction for time-aware recall.
//!
//! No external date crate and no LLM call: extracts relative expressions
//! (`ontem`, `semana passada`, `há 3 dias`, `last week`) and explicit `YYYY-MM`
//! / `YYYY-MM-DD` dates or month names so temporal queries (`o que decidimos
//! semana passada?`) surface relevant facts even without keyword overlap.

use crate::trigram::fold_latin;

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemporalWindow {
    pub start_ms: i64,
    pub end_ms: i64,
}

/// Converts a proleptic Gregorian civil date `(year, month 1..=12, day 1..=31)`
/// to days since Unix epoch (1970-01-01) using Howard Hinnant's algorithm.
fn days_from_civil(y: i64, m: u32, d: u32) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let d = d as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Inverse of [`days_from_civil`]: returns `(year, month 1..=12, day 1..=31)`.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

pub fn format_date_ymd(ts_ms: i64) -> String {
    let days = ts_ms.div_euclid(DAY_MS);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn normalize_lower(s: &str) -> String {
    s.to_lowercase().chars().map(fold_latin).collect()
}

fn has_phrase(haystack: &str, phrase: &str) -> bool {
    let mut start = 0;
    while let Some(idx) = haystack[start..].find(phrase) {
        let abs = start + idx;
        let left_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
        let right = abs + phrase.len();
        let right_ok = right == haystack.len()
            || !haystack[right..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric);
        if left_ok && right_ok {
            return true;
        }
        start = abs + phrase.len();
    }
    false
}

fn days_in_month(y: i64, m: u32) -> u32 {
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 30,
    }
}

fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn parse_explicit_iso_date(norm: &str) -> Option<TemporalWindow> {
    let bytes = norm.as_bytes();
    for i in 0..bytes.len() {
        if i + 7 > bytes.len() {
            break;
        }
        if !bytes[i].is_ascii_digit() {
            continue;
        }
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        if i + 10 <= bytes.len()
            && bytes[i + 4] == b'-'
            && bytes[i + 7] == b'-'
            && (i + 10 == bytes.len() || !bytes[i + 10].is_ascii_alphanumeric())
        {
            if let (Some(y), Some(m), Some(d)) = (
                parse_ascii_u32(&bytes[i..i + 4]).map(i64::from),
                parse_ascii_u32(&bytes[i + 5..i + 7]),
                parse_ascii_u32(&bytes[i + 8..i + 10]),
            ) {
                if let Some(day0) = days_from_civil(y, m, d) {
                    return Some(TemporalWindow {
                        start_ms: day0 * DAY_MS,
                        end_ms: (day0 + 1) * DAY_MS - 1,
                    });
                }
            }
        }
        if bytes[i + 4] == b'-' && (i + 7 == bytes.len() || !bytes[i + 7].is_ascii_alphanumeric()) {
            if let (Some(y), Some(m)) = (
                parse_ascii_u32(&bytes[i..i + 4]).map(i64::from),
                parse_ascii_u32(&bytes[i + 5..i + 7]),
            ) {
                if let (Some(d0), Some(d1)) = (
                    days_from_civil(y, m, 1),
                    days_from_civil(y, m, days_in_month(y, m)),
                ) {
                    return Some(TemporalWindow {
                        start_ms: d0 * DAY_MS,
                        end_ms: (d1 + 1) * DAY_MS - 1,
                    });
                }
            }
        }
    }
    None
}

fn parse_days_ago(norm: &str) -> Option<i64> {
    let toks: Vec<&str> = norm
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    for w in toks.windows(3) {
        if w[0] == "ha" && w[2].starts_with("dia") {
            if let Ok(n) = w[1].parse::<i64>() {
                return Some(n.clamp(1, 3650));
            }
        }
        if w[1] == "days" && w[2] == "ago" {
            if let Ok(n) = w[0].parse::<i64>() {
                return Some(n.clamp(1, 3650));
            }
        }
        if w[1] == "day" && w[2] == "ago" && w[0] == "1" {
            return Some(1);
        }
    }
    None
}

fn parse_named_month(norm: &str, now_ms: i64) -> Option<TemporalWindow> {
    const MONTHS: &[(&str, u32)] = &[
        ("janeiro", 1),
        ("january", 1),
        ("fevereiro", 2),
        ("february", 2),
        ("marco", 3),
        ("march", 3),
        ("abril", 4),
        ("april", 4),
        ("maio", 5),
        ("may", 5),
        ("junho", 6),
        ("june", 6),
        ("julho", 7),
        ("july", 7),
        ("agosto", 8),
        ("august", 8),
        ("setembro", 9),
        ("september", 9),
        ("outubro", 10),
        ("october", 10),
        ("novembro", 11),
        ("november", 11),
        ("dezembro", 12),
        ("december", 12),
    ];
    let toks: Vec<&str> = norm
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    for (i, tok) in toks.iter().enumerate() {
        let Some((_, month)) = MONTHS.iter().find(|(name, _)| name == tok) else {
            continue;
        };
        let preceded = i > 0 && matches!(toks[i - 1], "em" | "de" | "in" | "during" | "on");
        if !preceded {
            continue;
        }
        let (cur_y, cur_m, _) = civil_from_days(now_ms.div_euclid(DAY_MS));
        let explicit_y = toks
            .get(i + 1)
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&y| (1990..=2100).contains(&y))
            .or_else(|| {
                toks.get(i + 2)
                    .filter(|_| toks.get(i + 1) == Some(&"de"))
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|&y| (1990..=2100).contains(&y))
            });
        let year = explicit_y.unwrap_or_else(|| if *month > cur_m { cur_y - 1 } else { cur_y });
        let d0 = days_from_civil(year, *month, 1)?;
        let d1 = days_from_civil(year, *month, days_in_month(year, *month))?;
        return Some(TemporalWindow {
            start_ms: d0 * DAY_MS,
            end_ms: (d1 + 1) * DAY_MS - 1,
        });
    }
    None
}

/// Extracts a temporal constraint from `query` relative to `now_ms`.
pub fn extract_temporal_window(query: &str, now_ms: i64) -> Option<TemporalWindow> {
    let norm = normalize_lower(query);
    if let Some(w) = parse_explicit_iso_date(&norm) {
        return Some(w);
    }
    if let Some(n) = parse_days_ago(&norm) {
        return Some(TemporalWindow {
            start_ms: now_ms - (n + 1) * DAY_MS,
            end_ms: now_ms - (n - 1).max(0) * DAY_MS,
        });
    }
    if has_phrase(&norm, "anteontem") || has_phrase(&norm, "day before yesterday") {
        return Some(TemporalWindow {
            start_ms: now_ms - 3 * DAY_MS,
            end_ms: now_ms - DAY_MS,
        });
    }
    if has_phrase(&norm, "ontem") || has_phrase(&norm, "yesterday") {
        return Some(TemporalWindow {
            start_ms: now_ms - 2 * DAY_MS,
            end_ms: now_ms - DAY_MS / 2,
        });
    }
    if has_phrase(&norm, "hoje") || has_phrase(&norm, "today") {
        return Some(TemporalWindow {
            start_ms: now_ms - DAY_MS,
            end_ms: now_ms,
        });
    }
    if has_phrase(&norm, "semana passada") || has_phrase(&norm, "last week") {
        return Some(TemporalWindow {
            start_ms: now_ms - 14 * DAY_MS,
            end_ms: now_ms - 5 * DAY_MS,
        });
    }
    if has_phrase(&norm, "esta semana")
        || has_phrase(&norm, "essa semana")
        || has_phrase(&norm, "this week")
    {
        return Some(TemporalWindow {
            start_ms: now_ms - 7 * DAY_MS,
            end_ms: now_ms,
        });
    }
    if has_phrase(&norm, "mes passado") || has_phrase(&norm, "last month") {
        return Some(TemporalWindow {
            start_ms: now_ms - 62 * DAY_MS,
            end_ms: now_ms - 25 * DAY_MS,
        });
    }
    if has_phrase(&norm, "este mes")
        || has_phrase(&norm, "esse mes")
        || has_phrase(&norm, "this month")
    {
        return Some(TemporalWindow {
            start_ms: now_ms - 31 * DAY_MS,
            end_ms: now_ms,
        });
    }
    parse_named_month(&norm, now_ms)
}

/// Scores how close `ts_ms` is to `win` in `[0.0, 1.0]`.
/// Inside `[start_ms, end_ms]` returns `1.0`; decays smoothly outside and drops
/// to `0.0` beyond `max(window_span, 7 days)`.
pub fn temporal_proximity(ts_ms: i64, win: &TemporalWindow) -> f64 {
    if ts_ms >= win.start_ms && ts_ms <= win.end_ms {
        return 1.0;
    }
    let dist = if ts_ms < win.start_ms {
        win.start_ms - ts_ms
    } else {
        ts_ms - win.end_ms
    };
    let span = (win.end_ms - win.start_ms).max(7 * DAY_MS);
    if dist > span {
        return 0.0;
    }
    1.0 - (dist as f64 / span as f64) * 0.8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_pt_and_en_relative_windows() {
        let now = days_from_civil(2026, 6, 15).unwrap() * DAY_MS;
        let w = extract_temporal_window("o que decidimos semana passada?", now).unwrap();
        assert_eq!(w.start_ms, now - 14 * DAY_MS);
        assert_eq!(w.end_ms, now - 5 * DAY_MS);

        let y = extract_temporal_window("what broke yesterday?", now).unwrap();
        assert_eq!(temporal_proximity(now - DAY_MS, &y), 1.0);
        assert_eq!(temporal_proximity(now - 30 * DAY_MS, &y), 0.0);

        let d3 = extract_temporal_window("configuração feita há 3 dias", now).unwrap();
        assert_eq!(temporal_proximity(now - 3 * DAY_MS, &d3), 1.0);
    }

    #[test]
    fn extracts_explicit_dates_and_named_months() {
        let now = days_from_civil(2026, 6, 15).unwrap() * DAY_MS;
        let iso = extract_temporal_window("mudança de 2026-03-10", now).unwrap();
        assert_eq!(format_date_ymd(iso.start_ms), "2026-03-10");

        let mar = extract_temporal_window("decisão tomada em março", now).unwrap();
        assert_eq!(format_date_ymd(mar.start_ms), "2026-03-01");
        assert_eq!(format_date_ymd(mar.end_ms), "2026-03-31");

        // Named month in the future of current year resolves to previous year.
        let nov = extract_temporal_window("o que mudou in november", now).unwrap();
        assert_eq!(format_date_ymd(nov.start_ms), "2025-11-01");
    }

    #[test]
    fn handles_multibyte_utf8_without_panicking() {
        let now = days_from_civil(2026, 12, 16).unwrap() * DAY_MS;

        // Exact reproducer: '—' starts at byte index 6 (bytes 6..9).
        assert_eq!(
            extract_temporal_window("123456—verifica o bgp da borda", now),
            None
        );

        // Multibyte char immediately after YYYY-.
        assert_eq!(extract_temporal_window("erro 2026-—10 sem data", now), None);

        // Multibyte chars + emoji before an explicit ISO date.
        let w = extract_temporal_window("status — 🚀 mudança de 2026-03-10", now).unwrap();
        assert_eq!(format_date_ymd(w.start_ms), "2026-03-10");

        // Invalid date-like token followed by a valid ISO date.
        let w2 = extract_temporal_window("id 9999-99-99 em 2026-03-10", now).unwrap();
        assert_eq!(format_date_ymd(w2.start_ms), "2026-03-10");
    }
}
