//! `show`/`display` output as rows instead of a screen (`parse: true` on
//! `terminal_send` and `terminal_batch`). Templates: the user's own in
//! `<data root>/textfsm/<vendor>/<command>.textfsm` first (vendors with no
//! public templates: Datacom, ZTE OLT, FiberHome, Parks), then the
//! ntc-templates subset compiled in from `ntc-templates/` (Apache-2.0, see
//! `build.rs`), picked by its `index` as ntc's `parse_output` does. The
//! contract is netmiko's `use_textfsm`/`textfsm_template` and scrapli's
//! `textfsm_parse_output` (both MIT, ideas only): rows when a template fits,
//! the raw text when none does.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use serde_json::{Map, Value};
use textfsm_core::{Index, ListItem, Template, ValueOption};

static TEMPLATES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/ntc_templates.rs"));
const INDEX: &str = include_str!("../ntc-templates/index");

pub(crate) type Row = Map<String, Value>;
/// (template name, columns, rows)
pub(crate) type Parsed = (String, Vec<String>, Vec<Row>);

/// The ntc-templates platform of a Zerith vendor; any other name is used as
/// is (`huawei_ont`, or an ntc name). `zte_olt` lists `zxros` among its
/// aliases; a ZXAN screen the ZXR10 templates do not fit falls back to raw.
fn ntc_platform(vendor: &str) -> &str {
    match vendor {
        "cisco_iosxe" => "cisco_ios",
        "huawei_olt" => "huawei_smartax",
        "zte_olt" => "zte_zxros",
        "mikrotik_router_os" => "mikrotik_routeros",
        v => v,
    }
}

/// The template's name, its columns in template order and the rows in
/// `output` of `command` on `vendor`. `Err`: why not (no template, the
/// template rejected the output, no rows), for a note beside the raw text.
pub(crate) fn parse(vendor: &str, command: &str, output: &str) -> Result<Parsed, String> {
    parse_in(&zerith_core::Paths::resolve().root, vendor, command, output)
}

fn parse_in(root: &Path, vendor: &str, command: &str, output: &str) -> Result<Parsed, String> {
    let cmd = command.trim();
    let (name, texts) = user_template(root, vendor, cmd)
        .or_else(|| builtin(vendor, cmd))
        .ok_or_else(|| format!("no TextFSM template for {vendor} `{cmd}`"))?;
    let (cols, rows) = run(&texts, output)
        .map_err(|e| format!("TextFSM template {name} did not fit this output ({e})"))?;
    if rows.is_empty() {
        return Err(format!("TextFSM template {name} found no rows"));
    }
    Ok((name, cols, rows))
}

/// `<root>/textfsm/<vendor>/<words>.textfsm` for the longest leading run of
/// the command's words: `display ont info 0 1 2` tries
/// `display_ont_info_0_1_2`, then `display_ont_info_0_1`, ... `display`.
/// Only `[A-Za-z0-9._-]` survive in a word, so the name stays in that folder.
fn user_template(root: &Path, vendor: &str, cmd: &str) -> Option<(String, Vec<String>)> {
    let dir = root.join("textfsm").join(vendor);
    let words: Vec<String> = cmd
        .split('|')
        .next()?
        .split(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c)))
        .filter(|w| !w.is_empty() && !w.chars().all(|c| c == '.'))
        .map(str::to_ascii_lowercase)
        .collect();
    (1..=words.len()).rev().find_map(|n| {
        let file = format!("{}.textfsm", words[..n].join("_"));
        let text = std::fs::read_to_string(dir.join(&file)).ok()?;
        Some((format!("textfsm/{vendor}/{file}"), vec![text]))
    })
}

/// Reads the template index in the background, once: the first `parse` or
/// change check paid for it otherwise.
pub(crate) fn warm() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(|| builtin("cisco_ios", "show version"));
    });
}

/// The compiled-in ntc-templates for this vendor and command, by the index.
fn builtin(vendor: &str, cmd: &str) -> Option<(String, Vec<String>)> {
    static IDX: OnceLock<Index> = OnceLock::new();
    let idx = IDX.get_or_init(|| Index::parse_str(INDEX).expect("bundled ntc-templates index"));
    let attrs = HashMap::from([
        ("Command".to_string(), cmd.to_string()),
        ("Platform".to_string(), ntc_platform(vendor).to_string()),
    ]);
    let names = idx.find_match(&attrs)?.templates();
    let texts = names
        .iter()
        .map(|n| {
            TEMPLATES
                .iter()
                .find(|(f, _)| f == n)
                .map(|(_, t)| t.to_string())
        })
        .collect::<Option<Vec<_>>>()?;
    Some((names.join(":"), texts))
}

/// Every template over the whole output: the first gives the rows, each
/// other adds its new columns to the first row with the same `Key` values
/// (TextFSM's `CliTable.ParseCmd` and `TextTable.extend`, no sorting).
fn run(texts: &[String], output: &str) -> Result<(Vec<String>, Vec<Row>), String> {
    let (mut rows, mut cols, mut keys) = (Vec::<Row>::new(), Vec::<String>::new(), Vec::new());
    for (i, text) in texts.iter().enumerate() {
        let t = Template::parse_str(text).map_err(|e| e.to_string())?;
        let header: Vec<String> = t.header().iter().map(|h| h.to_lowercase()).collect();
        if keys.is_empty() {
            keys = t
                .values()
                .iter()
                .filter(|v| v.has_option(ValueOption::Key))
                .map(|v| v.name.to_lowercase())
                .collect();
        }
        let table: Vec<Row> = t
            .parser()
            .parse_text(output)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|r| {
                header
                    .iter()
                    .cloned()
                    .zip(r.into_iter().map(json))
                    .collect()
            })
            .collect();
        if i == 0 {
            (rows, cols) = (table, header);
            continue;
        }
        let new: Vec<String> = header.into_iter().filter(|h| !cols.contains(h)).collect();
        for (n, row) in rows.iter_mut().enumerate() {
            let other = if keys.is_empty() {
                table.get(n)
            } else {
                table
                    .iter()
                    .find(|o| keys.iter().all(|k| row.get(k) == o.get(k)))
            };
            for c in &new {
                let v = other.and_then(|o| o.get(c).cloned());
                row.insert(c.clone(), v.unwrap_or_else(|| Value::String(String::new())));
            }
        }
        cols.extend(new);
    }
    Ok((cols, rows))
}

fn json(v: textfsm_core::Value) -> Value {
    match v {
        textfsm_core::Value::Empty => Value::String(String::new()),
        textfsm_core::Value::Single(s) => Value::String(s),
        textfsm_core::Value::List(items) => Value::Array(
            items
                .into_iter()
                .map(|i| match i {
                    ListItem::String(s) => Value::String(s),
                    ListItem::Dict(d) => {
                        Value::Object(d.into_iter().map(|(k, v)| (k, Value::String(v))).collect())
                    }
                })
                .collect(),
        ),
    }
}

/// `output` as the model reads it with `parse: true`: a JSON table (the
/// column names, then one array per row) when a template fits, else the raw
/// text and a one-line note. Zerith's trailing `[...]` notes stay last.
pub(crate) fn render(vendor: &str, command: &str, output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let is_note = |l: &&str| l.starts_with('[') && l.ends_with(']');
    let end = lines.iter().rposition(|l| !is_note(l)).map_or(0, |i| i + 1);
    let (body, notes) = (lines[..end].join("\n"), &lines[end..]);
    let mut out = match parse(vendor, command, &body) {
        Ok((name, cols, rows)) => {
            let mut s = format!(
                "[parsed with TextFSM template {name}: {} rows; the first line names the columns]\n{}",
                rows.len(),
                Value::from(cols.clone())
            );
            for r in &rows {
                let vals: Vec<&Value> = cols.iter().map(|c| &r[c.as_str()]).collect();
                s.push('\n');
                s.push_str(&serde_json::to_string(&vals).unwrap_or_default());
            }
            s
        }
        Err(why) => format!("{body}\n[not parsed: {why}; raw output above]"),
    };
    for n in notes {
        out.push('\n');
        out.push_str(n);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Fixtures that fail today, as `platform/command/file`. Kept exact: a
    /// fix shows up as a failure until it leaves this list. textfsm-core
    /// 0.3.1 leaves a `List` value's unmatched optional group out, where
    /// Python TextFSM appends `None` (`status`/`size` of RouterOS `ping`).
    /// On ntc's whole suite for the fleet (903 fixtures) the same cause
    /// fails cisco_nxos `show ip interface` and cisco_xr `show
    /// running-config interface` too; nothing else.
    const KNOWN_FAILURES: &[&str] = &[
        "mikrotik_routeros/ping/mikrotik_routeros_ping_address.raw",
        "mikrotik_routeros/ping/mikrotik_routeros_ping_address_mac.raw",
        "mikrotik_routeros/ping/mikrotik_routeros_ping_address_unreachable.raw",
    ];

    /// The YAML the ntc-templates fixtures use: `parsed_sample:` with records
    /// of `key: "string"`, `key: []`, `key: ["a", "b"]` (JSON in all three)
    /// or `key:` and a block of `- "a"` items, strings and `[...]` folded
    /// over lines included. `None` on anything else.
    fn yml(text: &str) -> Option<Vec<Row>> {
        let mut rows: Vec<Row> = Vec::new();
        let mut list_key: Option<String> = None;
        // (inside a string, `[` depth outside strings)
        let open = |l: &str| {
            let (mut quoted, mut esc, mut depth) = (false, false, 0i32);
            for c in l.chars() {
                match (esc, quoted, c) {
                    (false, true, '\\') => esc = true,
                    (false, _, '"') => quoted = !quoted,
                    (false, false, '[') => depth += 1,
                    (false, false, ']') => depth -= 1,
                    _ => esc = false,
                }
            }
            (quoted, depth > 0)
        };
        let mut physical = text.lines();
        while let Some(first) = physical.next() {
            // A string or `[...]` folded over lines: `\` at the end joins
            // with nothing (`\ ` on the next line keeps a space), any other
            // break is a space.
            let mut line = first.to_string();
            while open(&line) != (false, false) {
                let next = physical.next()?.trim_start();
                if open(&line).0 && line.ends_with('\\') {
                    line.pop();
                    line.push_str(next.strip_prefix('\\').unwrap_or(next));
                } else {
                    line.push(' ');
                    line.push_str(next);
                }
            }
            let line = line.as_str();
            let t = line.trim();
            if t.is_empty() || t == "---" || t.starts_with("parsed_sample:") {
                continue;
            }
            if let Some(item) = line.strip_prefix("      - ") {
                let item = serde_json::from_str(item).ok()?;
                match rows.last_mut()?.get_mut(list_key.as_ref()?)? {
                    Value::Array(a) => a.push(item),
                    _ => return None,
                }
                continue;
            }
            let kv = if let Some(kv) = line.strip_prefix("  - ") {
                rows.push(Row::new());
                kv
            } else {
                line.strip_prefix("    ")?
            };
            let (k, v) = kv.split_once(':')?;
            let (k, v) = (k.trim().trim_matches('"').to_string(), v.trim());
            list_key = v.is_empty().then(|| k.clone());
            let v = if v.is_empty() {
                Value::Array(vec![])
            } else {
                serde_json::from_str(v).ok()?
            };
            rows.last_mut()?.insert(k, v);
        }
        Some(rows)
    }

    /// Runs every `<platform>/<command>/*.raw` under `dir` like ntc's
    /// `test_structured_data_against_parsed_reference_files.py` (command:
    /// the folder name with `_` as spaces) and returns the failures.
    fn check_dir(dir: &Path) -> (usize, Vec<String>) {
        let (mut ran, mut failed) = (0, Vec::new());
        let mut raws: Vec<PathBuf> = walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok().map(|e| e.into_path()))
            .filter(|p| p.extension().is_some_and(|x| x == "raw"))
            .collect();
        raws.sort();
        for raw in raws {
            let rel = raw.strip_prefix(dir).unwrap();
            let parts: Vec<String> = rel
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let [platform, cmd_dir, file] = &parts[..] else {
                continue;
            };
            let label = format!("{platform}/{cmd_dir}/{file}");
            let Some(expected) = std::fs::read_to_string(raw.with_extension("yml"))
                .ok()
                .and_then(|t| yml(&t))
            else {
                failed.push(format!("{label}: reference yml not readable"));
                continue;
            };
            ran += 1;
            let output = std::fs::read_to_string(&raw).unwrap();
            let got = match builtin(platform, &cmd_dir.replace('_', " ")) {
                None => Err("no template".to_string()),
                Some((_, texts)) => run(&texts, &output).map(|(_, rows)| rows),
            };
            match got {
                Ok(rows) if rows == expected => {}
                Ok(rows) => {
                    let diff = rows
                        .iter()
                        .zip(&expected)
                        .enumerate()
                        .find_map(|(i, (a, b))| {
                            let k = b.keys().chain(a.keys()).find(|k| a.get(*k) != b.get(*k))?;
                            Some(format!(
                                "row {i} `{k}`: {:?}, expected {:?}",
                                a.get(k),
                                b.get(k)
                            ))
                        });
                    failed.push(format!(
                        "{label}: {} rows, expected {}; {}",
                        rows.len(),
                        expected.len(),
                        diff.unwrap_or_default()
                    ));
                }
                Err(e) => failed.push(format!("{label}: {e}")),
            }
        }
        (ran, failed)
    }

    /// Our own regression over real ntc-templates fixtures, one or more per
    /// platform of the fleet. `NTC_TEMPLATES_TESTS=<ntc checkout>/tests`
    /// runs a whole upstream suite instead and only reports.
    #[test]
    fn bundled_templates_match_the_ntc_fixtures() {
        let upstream = std::env::var_os("NTC_TEMPLATES_TESTS").map(PathBuf::from);
        let dir = upstream
            .clone()
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ntc"));
        let (ran, failed) = check_dir(&dir);
        eprintln!("{ran} fixtures, {} failed", failed.len());
        failed.iter().for_each(|f| eprintln!("  {f}"));
        if upstream.is_none() {
            assert!(ran >= 8, "fixtures missing under {}", dir.display());
            let names: Vec<&str> = failed
                .iter()
                .map(|f| f.split(':').next().unwrap())
                .collect();
            assert_eq!(names, KNOWN_FAILURES, "{failed:#?}");
        }
    }

    #[test]
    fn a_user_template_wins_and_the_rest_falls_back_to_raw() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("textfsm/datacom_dmos");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("show_interface_brief.textfsm"),
            "Value PORT (\\S+)\nValue STATE (up|down)\n\nStart\n  ^${PORT}\\s+${STATE}\\s*$$ -> Record\n",
        )
        .unwrap();
        let out = "gigabit-ethernet-1/1/1  up\ngigabit-ethernet-1/1/2  down\n";
        let (name, cols, rows) = parse_in(
            root.path(),
            "datacom_dmos",
            "show interface brief | nomore",
            out,
        )
        .unwrap();
        assert_eq!(name, "textfsm/datacom_dmos/show_interface_brief.textfsm");
        assert_eq!(cols, ["port", "state"]);
        assert_eq!(rows[1]["state"], "down");
        let err = parse_in(root.path(), "datacom_dmos", "show running-config", out).unwrap_err();
        assert!(err.starts_with("no TextFSM template"), "{err}");
        // `..\` cannot leave the folder: the separators are dropped.
        assert!(parse_in(root.path(), "datacom_dmos", "..\\..\\x", out).is_err());
        // A Zerith vendor name reaches its ntc platform; a screen the template
        // does not fit stays raw.
        assert!(builtin("huawei_olt", "display ont autofind all").is_some());
        assert!(builtin("mikrotik_router_os", "/routing bgp peer print status").is_some());
        assert!(builtin("generic", "show version").is_none());
        let shown = render(
            "cisco_ios",
            "show clock",
            "garbage\n[tempo esgotado após 20s]",
        );
        assert!(shown.contains("[not parsed:"), "{shown}");
        assert!(shown.ends_with("[tempo esgotado após 20s]"), "{shown}");
    }
}
