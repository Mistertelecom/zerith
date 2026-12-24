//! Tool calls through the prompt. Muse is an agent with its own server-side
//! tools: it ignores OpenAI tool definitions and refuses to "use" tools it
//! does not have, but it cooperates with a decision-only contract (reply with
//! a bare JSON object naming the calls). Contract, wording and parser rules
//! ported from DaBinBinah/muse-bridge `src/muse2api/core/tools.py` (MIT),
//! which proved them against the live agent; extended here to find a call
//! block inside mixed text.
//!
//! Everything is best-effort: a reply that does not parse into calls of
//! offered tools is plain text.

use crate::{ToolCall, ToolDef};
use serde_json::Value;

pub const TOOL_TAG: &str = "<tool_call>";
pub const TOOL_END: &str = "</tool_call>";

pub const TOOL_CONTINUATION: &str = "The tool results above are real output the caller obtained for you: use them, do not re-check or re-run anything yourself. Reply now: either the tool_calls JSON for the next call(s), or the final answer.";

/// The block that teaches the reply format, with the tool schemas.
pub fn instructions(tools: &[ToolDef], tool_choice: Option<&str>) -> String {
    let spec: Vec<Value> = tools
        .iter()
        .map(|t| {
            serde_json::json!({
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect();
    let mut out = String::from(
        "If the request needs a tool, reply with ONLY this JSON and nothing else:\n\
         {\"tool_calls\":[{\"name\":\"<tool name>\",\"arguments\":{ ... }}]}\n\
         Several independent calls may go in the same list. You are only DECIDING whether a tool call should be made: do NOT perform the action, do NOT browse, do NOT invent results. The caller executes the tool and sends the result back to you; use it to continue. Otherwise reply normally.\n\nTool schemas:\n",
    );
    out.push_str(&Value::Array(spec).to_string());
    out.push_str(&choice_line(tool_choice));
    out
}

/// A short reminder for follow-up messages in a thread that already has the
/// full instructions.
pub fn reminder(tool_choice: Option<&str>) -> String {
    format!(
        "(Reminder: to call a tool, reply with ONLY {{\"tool_calls\":[{{\"name\":...,\"arguments\":{{...}}}}]}} using the tool schemas given earlier in this chat.){}",
        choice_line(tool_choice)
    )
}

fn choice_line(tool_choice: Option<&str>) -> String {
    match tool_choice.map(str::trim) {
        None | Some("") | Some("auto") | Some("none") => String::new(),
        Some("required") | Some("any") => {
            "\nThis request MUST be answered with the tool_calls JSON: pick the most suitable tool now."
                .into()
        }
        Some(name) => format!(
            "\nThis request MUST be answered with the tool_calls JSON calling the function \"{name}\"."
        ),
    }
}

/// An assistant turn's calls in the taught format, so the model recognises
/// its own earlier decisions when a transcript is replayed.
pub fn render_calls(calls: &[ToolCall]) -> String {
    let list: Vec<Value> = calls
        .iter()
        .map(|c| {
            let args = serde_json::from_str::<Value>(&c.arguments)
                .unwrap_or_else(|_| Value::String(c.arguments.clone()));
            serde_json::json!({"name": c.name, "arguments": args})
        })
        .collect();
    serde_json::json!({ "tool_calls": list }).to_string()
}

fn new_call_id() -> String {
    let b = super::noise::random::<12>();
    let mut s = String::from("call_");
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

fn loads_lenient(payload: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(payload.trim()).ok()?;
    match v {
        // a JSON string holding JSON (double-encoded)
        Value::String(s) => serde_json::from_str(&s).ok(),
        other => Some(other),
    }
}

fn strip_fences(s: &str) -> &str {
    let t = s.trim();
    let t = match t.strip_prefix("```") {
        Some(rest) => match rest.find('\n') {
            Some(nl)
                if rest[..nl]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') =>
            {
                &rest[nl + 1..]
            }
            _ => rest,
        },
        None => t,
    };
    t.strip_suffix("```").unwrap_or(t).trim()
}

fn normalize_call(v: &Value, known: &[&str]) -> Option<ToolCall> {
    let obj = v.as_object()?;
    // {"name","arguments"} or OpenAI's {"function":{"name","arguments"}}
    let inner = obj
        .get("function")
        .and_then(Value::as_object)
        .unwrap_or(obj);
    let name = inner.get("name")?.as_str()?.trim();
    if name.is_empty() || (!known.is_empty() && !known.contains(&name)) {
        return None;
    }
    let args = match inner.get("arguments").or_else(|| inner.get("parameters")) {
        None | Some(Value::Null) => "{}".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    Some(ToolCall {
        id: new_call_id(),
        name: name.to_string(),
        arguments: args,
    })
}

/// Calls inside one parsed payload: a `{"tool_calls": [...]}` wrapper, a
/// list of calls, or (inside tags only) one bare call.
fn calls_in(v: &Value, known: &[&str], bare_call_ok: bool) -> Vec<ToolCall> {
    match v {
        Value::Object(o) if o.get("tool_calls").is_some_and(Value::is_array) => o["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| normalize_call(c, known))
            .collect(),
        Value::Object(_) if bare_call_ok => normalize_call(v, known).into_iter().collect(),
        Value::Array(list) if bare_call_ok => list
            .iter()
            .filter_map(|c| normalize_call(c, known))
            .collect(),
        _ => Vec::new(),
    }
}

/// End of the JSON value that starts at `s[0] == '{'`, string-aware.
fn balanced_end(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, c) in s.char_indices() {
        if in_str {
            match c {
                _ if esc => esc = false,
                '\\' => esc = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' | '[' => depth += 1,
            '}' | ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + c.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

/// A `{"tool_calls": [...]}` object whose every call is complete but whose own
/// `]}` is missing or wrong, closed properly, and where it ended. A model
/// ended one with `}]}}</parameter></invoke>` and the whole call went to the
/// user as the answer. Half a call (cut inside its arguments) is not repaired.
fn close_wrapper(s: &str) -> Option<(String, usize)> {
    let mut stack = Vec::new();
    let mut in_str = false;
    let mut esc = false;
    let mut last_call = None;
    for (i, c) in s.char_indices() {
        if in_str {
            match c {
                _ if esc => esc = false,
                '\\' => esc = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' | '[' => stack.push(c),
            '}' | ']' => {
                if stack.last() != Some(if c == '}' { &'{' } else { &'[' }) {
                    break;
                }
                stack.pop();
                if c == '}' && stack == ['{', '['] {
                    last_call = Some(i + 1);
                }
            }
            c if stack == ['{', '['] && c != ',' && !c.is_whitespace() => break,
            _ => {}
        }
    }
    // Something began after the last whole call: it was cut, so nothing runs.
    let end = last_call.filter(|_| stack == ['{', '['])?;
    let junk = s[end..].trim_start();
    let upto = if junk.starts_with("</") || junk.trim_matches([']', '}', ' ', '\n']).is_empty() {
        s.len()
    } else {
        end
    };
    Some((format!("{}]}}", &s[..end]), upto))
}

/// Whether `s` (starting at a `{`) opens a `{"tool_calls"` object.
fn opens_tool_object(s: &str) -> bool {
    s.strip_prefix('{')
        .map(|r| r.trim_start().starts_with("\"tool_calls\""))
        .unwrap_or(false)
}

/// Splits a reply into `(text, calls)`. Accepts, in this order:
/// `<tool_call>` tag blocks (an unclosed one at the end counts), fenced or
/// bare `{"tool_calls": [...]}` objects anywhere in the text, and a whole
/// reply that is such an object. Calls naming a tool that was not offered
/// are dropped; if nothing valid remains the reply is plain text, untouched.
pub fn parse(text: &str, tools: &[ToolDef]) -> (String, Vec<ToolCall>) {
    let known: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    let mut calls = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();

    // 1. tag blocks
    let mut at = 0;
    while let Some(rel) = text[at..].find(TOOL_TAG) {
        let start = at + rel;
        let body_start = start + TOOL_TAG.len();
        let (body_end, end) = match text[body_start..].find(TOOL_END) {
            Some(e) => (body_start + e, body_start + e + TOOL_END.len()),
            None => (text.len(), text.len()),
        };
        if let Some(v) = loads_lenient(strip_fences(&text[body_start..body_end])) {
            calls.extend(calls_in(&v, &known, true));
        }
        // every tag block leaves the text, parsed or not: half a call helps nobody
        spans.push((start, end));
        at = end;
    }

    // 2. fenced blocks and bare objects carrying "tool_calls"
    if spans.is_empty() {
        let mut i = 0;
        while i < text.len() {
            let rest = &text[i..];
            if let Some(after) = rest.strip_prefix("```") {
                let Some(close) = after.find("```").map(|c| c + 3) else {
                    break;
                };
                let block = &rest[..close + 3];
                if let Some(v) = loads_lenient(strip_fences(block)) {
                    let found = calls_in(&v, &known, false);
                    if !found.is_empty() {
                        calls.extend(found);
                        spans.push((i, i + close + 3));
                    }
                }
                i += close + 3;
                continue;
            }
            if rest.starts_with('{') && opens_tool_object(rest) {
                let whole = balanced_end(rest)
                    .and_then(|end| Some((loads_lenient(&rest[..end])?, end)))
                    .or_else(|| {
                        let (fixed, end) = close_wrapper(rest)?;
                        Some((loads_lenient(&fixed)?, end))
                    });
                if let Some((v, end)) = whole {
                    let found = calls_in(&v, &known, false);
                    if !found.is_empty() {
                        calls.extend(found);
                        spans.push((i, i + end));
                        i += end;
                        continue;
                    }
                }
            }
            i += rest.chars().next().map_or(1, char::len_utf8);
        }
    }

    // 3. the whole reply as one payload (also catches double-encoded JSON)
    if calls.is_empty() && spans.is_empty() {
        if let Some(v) = loads_lenient(strip_fences(text)) {
            let found = calls_in(&v, &known, false);
            if !found.is_empty() {
                return (String::new(), found);
            }
        }
    }

    // nothing valid: the reply is plain text, except that a broken tag block
    // still leaves (half a call helps nobody)
    if calls.is_empty() && !text.contains(TOOL_TAG) {
        return (text.to_string(), Vec::new());
    }
    let mut content = String::new();
    let mut last = 0;
    for (a, b) in spans {
        content.push_str(&text[last..a]);
        last = b;
    }
    content.push_str(&text[last..]);
    (content.trim().to_string(), calls)
}

/// Stream gate: passes plain text through as it arrives and holds back
/// anything that may be a call block (`<tool_call>`, a fence, a
/// `{"tool_calls"` object), so a call never leaks into the visible answer. A
/// held fence or object that turns out not to be a call is released as soon
/// as it closes; whatever is still held at the end goes through [`parse`].
#[derive(Debug, Default)]
pub struct Gate {
    pending: String,
    held: String,
    holding: bool,
    found_calls: bool,
}

const MARKERS: [&str; 2] = [TOOL_TAG, "```"];

impl Gate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Text that is safe to show now.
    pub fn feed(&mut self, delta: &str, tools: &[ToolDef]) -> String {
        if self.holding {
            self.held.push_str(delta);
            return self.try_release(tools);
        }
        self.pending.push_str(delta);
        self.scan(tools)
    }

    fn scan(&mut self, tools: &[ToolDef]) -> String {
        let p = std::mem::take(&mut self.pending);
        // earliest marker
        let mut cut: Option<usize> = None;
        for m in MARKERS {
            if let Some(i) = p.find(m) {
                cut = Some(cut.map_or(i, |c: usize| c.min(i)));
            }
        }
        for (i, _) in p.match_indices('{') {
            if cut.is_some_and(|c| c <= i) {
                break;
            }
            if opens_tool_object(&p[i..]) {
                cut = Some(i);
                break;
            }
        }
        if let Some(i) = cut {
            let out = p[..i].to_string();
            self.held = p[i..].to_string();
            self.holding = true;
            let more = self.try_release(tools);
            return out + &more;
        }
        // hold a tail that may still become a marker
        let mut keep_from = p.len();
        for m in MARKERS {
            for k in (1..m.len()).rev() {
                if p.len() >= k
                    && p.is_char_boundary(p.len() - k)
                    && m.starts_with(&p[p.len() - k..])
                {
                    keep_from = keep_from.min(p.len() - k);
                    break;
                }
            }
        }
        if let Some(i) = p.rfind('{') {
            let tail = p[i + 1..].trim_start();
            if "\"tool_calls\"".starts_with(tail) {
                keep_from = keep_from.min(i);
            }
        }
        self.pending = p[keep_from..].to_string();
        p[..keep_from].to_string()
    }

    /// A held block that closed without being a call goes back to the text.
    fn try_release(&mut self, tools: &[ToolDef]) -> String {
        if self.found_calls || self.held.starts_with(TOOL_TAG) {
            return String::new();
        }
        let end = if self.held.starts_with("```") {
            self.held[3..].find("```").map(|c| c + 6)
        } else if self.held.starts_with('{') {
            balanced_end(&self.held)
        } else {
            None
        };
        let Some(end) = end else {
            return String::new();
        };
        let block = self.held[..end].to_string();
        let (_, calls) = parse(&block, tools);
        if !calls.is_empty() {
            self.found_calls = true;
            return String::new();
        }
        let rest = self.held[end..].to_string();
        self.held.clear();
        self.holding = false;
        self.pending.push_str(&rest);
        block + &self.scan(tools)
    }

    /// Everything still held: text to show and the calls found in it.
    pub fn finish(&mut self, tools: &[ToolDef]) -> (String, Vec<ToolCall>) {
        let mut rest = std::mem::take(&mut self.held);
        rest.push_str(&std::mem::take(&mut self.pending));
        self.holding = false;
        parse(&rest, tools)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools() -> Vec<ToolDef> {
        vec![
            ToolDef {
                name: "read_file".into(),
                description: "Read a file".into(),
                parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
            },
            ToolDef {
                name: "bash".into(),
                description: "Run".into(),
                parameters: json!({"type":"object"}),
            },
        ]
    }

    const CANNED: &str = r#"{"tool_calls":[{"name":"read_file","arguments":{"path":"a.rs"}}]}"#;

    #[test]
    fn a_bare_or_fenced_reply_becomes_calls() {
        let (text, calls) = parse(CANNED, &tools());
        assert_eq!(text, "");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert!(calls[0].id.starts_with("call_") && calls[0].id.len() == 29);
        assert_eq!(
            serde_json::from_str::<Value>(&calls[0].arguments).unwrap(),
            json!({"path":"a.rs"})
        );
        let (text, calls) = parse(&format!("```json\n{CANNED}\n```"), &tools());
        assert_eq!((text.as_str(), calls.len()), ("", 1));
        let parallel = r#"{"tool_calls":[{"name":"bash","arguments":{}},{"name":"read_file","arguments":{"path":"b"}}]}"#;
        let names: Vec<String> = parse(parallel, &tools())
            .1
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, ["bash", "read_file"]);
        // OpenAI's own shape, string arguments kept verbatim
        let openai = r#"{"tool_calls":[{"type":"function","function":{"name":"bash","arguments":"{\"cmd\":\"ls\"}"}}]}"#;
        assert_eq!(parse(openai, &tools()).1[0].arguments, r#"{"cmd":"ls"}"#);
    }

    #[test]
    fn mixed_text_keeps_the_prose_and_extracts_the_block() {
        let reply =
            format!("Vou ler o arquivo primeiro.\n\n```json\n{CANNED}\n```\nDepois explico.");
        let (text, calls) = parse(&reply, &tools());
        assert_eq!(calls.len(), 1);
        assert_eq!(text, "Vou ler o arquivo primeiro.\n\n\nDepois explico.");
        let inline = format!("Checking. {CANNED} done");
        let (text, calls) = parse(&inline, &tools());
        assert_eq!((text.as_str(), calls.len()), ("Checking.  done", 1));
        // Hermes tags, with a preamble, and an unclosed one at the end
        let tagged = format!(
            "Ok.\n{TOOL_TAG}\n{{\"name\":\"bash\",\"arguments\":{{\"cmd\":\"ls\"}}}}\n{TOOL_END}"
        );
        let (text, calls) = parse(&tagged, &tools());
        assert_eq!((text.as_str(), calls[0].name.as_str()), ("Ok.", "bash"));
        let open = format!("{TOOL_TAG}{{\"name\":\"bash\",\"arguments\":{{}}}}");
        assert_eq!(parse(&open, &tools()).1.len(), 1);
    }

    #[test]
    fn malformed_or_foreign_json_is_plain_text() {
        for reply in [
            "No tools needed, here is the answer.",
            r#"{"answer": "just data"}"#,
            r#"{"tool_calls": [{"name": "read_file", "arguments": {"path": "x"}"#, // truncated
            r#"{"tool_calls":[{"name":"rm_rf_everything","arguments":{}}]}"#,      // not offered
            "```rust\nfn main() {}\n```",
            r#"{"tool_calls": "nope"}"#,
        ] {
            let (text, calls) = parse(reply, &tools());
            assert!(calls.is_empty(), "{reply}");
            assert_eq!(text, reply);
        }
        // a broken tag block leaves the text but yields no call
        let (text, calls) = parse(&format!("Checking.{TOOL_TAG}{{\"name\": \"a\""), &tools());
        assert_eq!((text.as_str(), calls.len()), ("Checking.", 0));
        // double-encoded JSON still parses
        let double = serde_json::to_string(CANNED).unwrap();
        assert_eq!(parse(&double, &tools()).1.len(), 1);
    }

    #[test]
    fn a_wrapper_closed_wrong_still_runs_its_whole_calls() {
        let call = r#"{"name":"bash","arguments":{"steps":[{"a":"x]}"},{"a":"y"}]}}"#;
        for (reply, text, n) in [
            (
                format!("{{\"tool_calls\":[{call}</parameter>\n</invoke>\n"),
                "",
                1,
            ),
            (format!("{{\"tool_calls\":[{call}}}"), "", 1),
            (format!("{{\"tool_calls\":[{call},{call}"), "", 2),
            (format!("Vou ver. {{\"tool_calls\":[{call}"), "Vou ver.", 1),
        ] {
            let (t, calls) = parse(&reply, &tools());
            assert_eq!((t.as_str(), calls.len()), (text, n), "{reply}");
            let args: Value = serde_json::from_str(&calls[0].arguments).unwrap();
            assert_eq!(args["steps"][0]["a"], "x]}");
            assert_eq!(run_gate(&[&reply[..20], &reply[20..]]).1.len(), n);
        }
        // The second call was cut in the middle: nothing runs.
        let half = format!("{{\"tool_calls\":[{call},{{\"name\":\"bash\",\"argu");
        assert!(parse(&half, &tools()).1.is_empty());
    }

    fn run_gate(chunks: &[&str]) -> (String, Vec<ToolCall>) {
        let t = tools();
        let mut g = Gate::new();
        let mut shown = String::new();
        for c in chunks {
            shown.push_str(&g.feed(c, &t));
        }
        let (rest, calls) = g.finish(&t);
        shown.push_str(&rest);
        (shown, calls)
    }

    #[test]
    fn the_gate_never_leaks_a_call_and_releases_ordinary_blocks() {
        // a bare call split across deltas: nothing shown
        let (shown, calls) = run_gate(&[
            "{\"tool",
            "_calls\":[{\"name\":\"bash\",",
            "\"arguments\":{}}]}",
        ]);
        assert_eq!((shown.as_str(), calls.len()), ("", 1));
        // prose, then a fenced call
        let (shown, calls) = run_gate(&[
            "Vou ver.\n``",
            "`json\n{\"tool_calls\":[{\"name\":\"bash\",\"arguments\":{}}]}\n``",
            "`",
        ]);
        assert_eq!(calls.len(), 1);
        // the prose streamed live, newline included; the fence never showed
        assert_eq!(shown, "Vou ver.\n");
        // plain text streams through untouched
        let (shown, calls) = run_gate(&["hello ", "world", "!"]);
        assert_eq!((shown.as_str(), calls.len()), ("hello world!", 0));
        // an ordinary code block is released, and text after it keeps flowing
        let t = tools();
        let mut g = Gate::new();
        let mut live = g.feed("Exemplo:\n```rust\nfn x() {}\n", &t);
        assert_eq!(live, "Exemplo:\n");
        live.push_str(&g.feed("```\ndepois", &t));
        assert_eq!(live, "Exemplo:\n```rust\nfn x() {}\n```\ndepois");
        assert_eq!(g.finish(&t), (String::new(), vec![]));
        // JSON that is not a call is released once it closes
        let (shown, calls) = run_gate(&["{\"answer\": ", "1} ok"]);
        assert_eq!((shown.as_str(), calls.len()), ("{\"answer\": 1} ok", 0));
        // a dangling partial marker at the very end is flushed as text
        let (shown, _) = run_gate(&["tail <tool_c"]);
        assert_eq!(shown, "tail <tool_c");
    }

    #[test]
    fn instructions_carry_the_schemas_and_the_choice() {
        let t = tools();
        let text = instructions(&t, None);
        assert!(text.contains("\"read_file\"") && text.contains("only DECIDING"));
        assert!(!text.contains("MUST"));
        assert!(instructions(&t, Some("required")).contains("MUST be answered"));
        assert!(instructions(&t, Some("bash")).contains("calling the function \"bash\""));
        assert!(reminder(None).contains("tool_calls"));
        let rendered = render_calls(&[ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: "{\"cmd\":\"ls\"}".into(),
        }]);
        assert_eq!(
            rendered,
            r#"{"tool_calls":[{"arguments":{"cmd":"ls"},"name":"bash"}]}"#
        );
    }
}
