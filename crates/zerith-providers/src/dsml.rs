//! DeepSeek's own tool-call markup (DSML) when it reaches the answer's text.
//!
//! DeepSeek V3.2 and later write a call as
//! `<｜DSML｜function_calls><｜DSML｜invoke name="t"><｜DSML｜parameter name="k"
//! string="true">v</｜DSML｜parameter></｜DSML｜invoke></｜DSML｜function_calls>`,
//! and the provider's server turns it into `tool_calls`. Now and then it does
//! not, and the markup arrives as plain text (seen as `<｜DSML｜ calls>`, with a
//! space): the call never ran, and in one chat a subagent handed the markup to
//! its parent as its final report. Another time the server parsed the call and
//! left a garbled copy of it in the text.

use crate::{ToolCall, ToolDef};
use serde_json::{Map, Value};

/// Whether `text` may hold the markup: the cheap test before [`recover`].
pub fn present(text: &str) -> bool {
    text.contains("DSML")
}

enum Tag<'a> {
    Open { name: &'a str, attrs: &'a str },
    Close { name: &'a str },
}

fn bar(s: &str) -> Option<&str> {
    s.strip_prefix('｜').or_else(|| s.strip_prefix('|'))
}

/// The DSML tag `s` starts with (`s` begins with `<`) and its length in bytes.
fn tag_at(s: &str) -> Option<(Tag<'_>, usize)> {
    let rest = s.strip_prefix('<')?;
    let (close, rest) = match rest.strip_prefix('/') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let rest = bar(bar(rest)?.strip_prefix("DSML")?)?.trim_start();
    let word = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    if word == 0 {
        return None;
    }
    let (name, after) = rest.split_at(word);
    let gt = after.find('>')?;
    let attrs = &after[..gt];
    if attrs.contains(['<', '\n']) {
        return None;
    }
    let len = s.len() - after.len() + gt + 1;
    Some((
        if close {
            Tag::Close { name }
        } else {
            Tag::Open { name, attrs }
        },
        len,
    ))
}

/// The value of `key="..."` among a tag's attributes.
fn attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("{key}=\"");
    let mut from = 0;
    while let Some(i) = attrs[from..].find(&pat) {
        let at = from + i;
        let start = at + pat.len();
        let end = start + attrs[start..].find('"')?;
        if at == 0 || attrs[..at].ends_with(char::is_whitespace) {
            return Some(&attrs[start..end]);
        }
        from = end;
    }
    None
}

fn new_call_id() -> String {
    use std::hash::BuildHasher;
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let h = std::collections::hash_map::RandomState::new().hash_one(n);
    format!("call_dsml_{h:016x}")
}

/// Splits `text` into what stays as text and the calls its markup holds.
/// Every DSML tag leaves the text, parsed or not, with what sits inside a
/// call: half a call helps nobody. A call that names a tool not offered, or
/// that is cut before its `invoke` closes, is dropped. Inside a fenced code
/// block nothing is touched: that is someone writing about the markup. Text
/// with no DSML tag comes back as it was.
pub fn recover(text: &str, tools: &[ToolDef]) -> (String, Vec<ToolCall>) {
    let known: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    let mut out = String::with_capacity(text.len());
    let mut calls = Vec::new();
    let mut touched = false;
    let mut in_calls = false;
    let mut invoke: Option<(String, Map<String, Value>)> = None;
    // name, raw string (`string="true"`), value so far
    let mut param: Option<(String, bool, String)> = None;
    let mut fenced = false;
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let inside = in_calls || invoke.is_some() || param.is_some();
        if !inside && rest.starts_with("```") && (i == 0 || text[..i].ends_with('\n')) {
            fenced = !fenced;
            out.push_str("```");
            i += 3;
            continue;
        }
        if !fenced && rest.starts_with('<') {
            if let Some((tag, len)) = tag_at(rest) {
                touched = true;
                match tag {
                    Tag::Open {
                        name: "invoke",
                        attrs,
                    } => {
                        param = None;
                        // A nameless invoke still swallows its body.
                        invoke = Some((
                            attr(attrs, "name").unwrap_or_default().to_string(),
                            Map::new(),
                        ));
                    }
                    Tag::Open {
                        name: "parameter",
                        attrs,
                    } => {
                        param = Some((
                            attr(attrs, "name").unwrap_or_default().to_string(),
                            attr(attrs, "string") != Some("false"),
                            String::new(),
                        ));
                    }
                    Tag::Close { name: "parameter" } => {
                        if let (Some((name, raw, v)), Some((_, args))) =
                            (param.take(), invoke.as_mut())
                        {
                            if !name.is_empty() {
                                let value = if raw {
                                    Value::String(v)
                                } else {
                                    serde_json::from_str(v.trim()).unwrap_or(Value::String(v))
                                };
                                args.insert(name, value);
                            }
                        }
                    }
                    Tag::Close { name: "invoke" } => {
                        param = None;
                        if let Some((name, args)) = invoke.take() {
                            if known.contains(&name.as_str()) {
                                calls.push(ToolCall {
                                    id: new_call_id(),
                                    name,
                                    arguments: Value::Object(args).to_string(),
                                });
                            }
                        }
                    }
                    // `calls`, `function_calls` or a name of a later version.
                    Tag::Open { .. } => in_calls = true,
                    Tag::Close { .. } => {
                        in_calls = false;
                        invoke = None;
                        param = None;
                    }
                }
                i += len;
                continue;
            }
        }
        let Some(c) = rest.chars().next() else { break };
        match param.as_mut() {
            Some((_, _, v)) => v.push(c),
            None if !in_calls && invoke.is_none() => out.push(c),
            None => {}
        }
        i += c.len_utf8();
    }
    if !touched {
        return (text.to_string(), Vec::new());
    }
    (out.trim().to_string(), calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(names: &[&str]) -> Vec<ToolDef> {
        names
            .iter()
            .map(|n| ToolDef {
                name: (*n).to_string(),
                description: String::new(),
                parameters: serde_json::json!({"type": "object"}),
            })
            .collect()
    }

    fn args(c: &ToolCall) -> Value {
        serde_json::from_str(&c.arguments).unwrap()
    }

    #[test]
    fn a_call_written_as_text_becomes_a_call() {
        let text = "Vou conferir a tela.\n\n<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"browser\">\n<｜DSML｜ parameter name=\"action\" string=\"true\">screenshot</｜DSML｜ parameter>\n<｜DSML｜ parameter name=\"question\" string=\"true\">O botão Salvar aparece?</｜DSML｜ parameter>\n</｜DSML｜ invoke>\n</｜DSML｜ calls>";
        let (rest, calls) = recover(text, &tools(&["browser", "read_file"]));
        assert_eq!(rest, "Vou conferir a tela.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "browser");
        assert_eq!(
            args(&calls[0]),
            serde_json::json!({"action": "screenshot", "question": "O botão Salvar aparece?"})
        );
        assert!(calls[0].id.starts_with("call_dsml_"));
    }

    #[test]
    fn the_documented_form_and_json_values_parse() {
        let text = "<｜DSML｜function_calls><｜DSML｜invoke name=\"shell\"><｜DSML｜parameter name=\"command\" string=\"true\">cargo test</｜DSML｜parameter><｜DSML｜parameter name=\"timeout_secs\" string=\"false\">120</｜DSML｜parameter></｜DSML｜invoke><｜DSML｜invoke name=\"read_file\"><｜DSML｜parameter name=\"path\" string=\"true\">src/a <b>.rs</｜DSML｜parameter></｜DSML｜invoke></｜DSML｜function_calls>";
        let (rest, calls) = recover(text, &tools(&["shell", "read_file"]));
        assert_eq!(rest, "");
        assert_eq!(calls.len(), 2);
        assert_eq!(
            args(&calls[0]),
            serde_json::json!({"command": "cargo test", "timeout_secs": 120})
        );
        assert_eq!(args(&calls[1]), serde_json::json!({"path": "src/a <b>.rs"}));
        assert_ne!(calls[0].id, calls[1].id);
    }

    #[test]
    fn a_value_keeps_its_lines_and_fences() {
        let body = "# Título\n\n```sh\nnpm test\n```\n";
        let text = format!(
            "<｜DSML｜ calls><｜DSML｜ invoke name=\"write_file\"><｜DSML｜ parameter name=\"content\" string=\"true\">{body}</｜DSML｜ parameter></｜DSML｜ invoke></｜DSML｜ calls>"
        );
        let (_, calls) = recover(&text, &tools(&["write_file"]));
        assert_eq!(args(&calls[0])["content"], body);
    }

    #[test]
    fn leftovers_and_unknown_tools_leave_the_text_without_running() {
        // A garbled copy next to a call the server did parse.
        let text = "\n<｜DSML｜ invoke name=\"header\">x</｜DSML｜ parameter>\n<｜DSML｜ parameter name=\"path\" string=\"true\">src/app.ts</｜DSML｜ parameter>\n</｜DSML｜ invoke>\n</｜DSML｜ calls>";
        let (rest, calls) = recover(text, &tools(&["read_file"]));
        assert_eq!(rest, "");
        assert!(calls.is_empty());
        // Closing tags alone.
        let (rest, calls) = recover("Pronto.\n</｜DSML｜ invoke>\n</｜DSML｜ calls>", &[]);
        assert_eq!(rest, "Pronto.");
        assert!(calls.is_empty());
    }

    #[test]
    fn a_call_cut_before_it_closes_is_dropped() {
        let text = "Lendo.\n<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"read_file\">\n<｜DSML｜ parameter name=\"path\" string=\"true\">src/ma";
        let (rest, calls) = recover(text, &tools(&["read_file"]));
        assert_eq!(rest, "Lendo.");
        assert!(calls.is_empty());
    }

    #[test]
    fn markup_inside_a_code_block_or_prose_stays() {
        let text =
            "O formato é:\n```\n<｜DSML｜invoke name=\"read_file\"></｜DSML｜invoke>\n```\nfim";
        let (rest, calls) = recover(text, &tools(&["read_file"]));
        assert_eq!(rest, text);
        assert!(calls.is_empty());
        let prose = "O DSML do DeepSeek usa barras largas.";
        assert_eq!(recover(prose, &[]), (prose.to_string(), Vec::new()));
    }
}
