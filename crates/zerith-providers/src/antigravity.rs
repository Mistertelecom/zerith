//! `daily-cloudcode-pa.googleapis.com/v1internal`: what an Antigravity
//! subscription answers on, the same endpoint and headers 9router uses.
//!
//! Gemini's wire, wrapped: `{model, project?, request: {contents,
//! systemInstruction, tools, generationConfig}}`, answered as SSE where every
//! `data:` is `{response: {candidates, usageMetadata}}`. Only the `daily`
//! host lists Gemini 4 (Hydrogen, Argon); the stable one stops at 3.x.

use crate::{
    Cancel, ChatRequest, Client, Completion, ProviderError, Result, Role, StreamEvent, ToolCall,
    Usage,
};
use serde_json::{json, Value};

pub const BASE_URL: &str = "https://daily-cloudcode-pa.googleapis.com";
/// Without an Antigravity user agent the API answers 403 "no valid license".
pub const USER_AGENT: &str = "antigravity/hub/2.24.0 windows/amd64";
// Google's `resource:method`, so the version sits in the path, not the base.
const PATH: &str = "v1internal:streamGenerateContent?alt=sse";
/// Gemini 3+ refuses a replayed `functionCall` without a thought signature.
/// The real one is not kept across turns; this value is the documented way to
/// say so, and is what 9router sends too.
const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";

pub(crate) fn body(req: &ChatRequest, project: Option<&str>) -> Value {
    let image_turns =
        crate::images::active_image_message_indices(&req.messages, crate::images::MAX_IMAGE_TURNS);
    let mut system = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    // tool_call_id → name: a functionResponse must repeat the call's name
    let mut names = std::collections::HashMap::new();
    for (idx, m) in req.messages.iter().enumerate() {
        let (role, parts) = match m.role {
            Role::System => {
                system.push(json!({"text": m.content}));
                continue;
            }
            Role::User => {
                let mut parts = vec![json!({"text": m.content})];
                if !m.synthetic && image_turns.contains(&idx) {
                    parts.extend(
                        crate::images::local_images(&m.content)
                            .iter()
                            .map(|i| json!({"inlineData": {"mimeType": i.mime, "data": i.data}})),
                    );
                }
                ("user", parts)
            }
            Role::Assistant => {
                let mut parts = Vec::new();
                if !m.content.is_empty() {
                    parts.push(json!({"text": m.content}));
                }
                for c in &m.tool_calls {
                    names.insert(c.id.clone(), c.name.clone());
                    let args: Value = serde_json::from_str::<Value>(&c.arguments)
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({}));
                    parts.push(json!({
                        "functionCall": {"name": c.name, "args": args, "id": c.id},
                        "thoughtSignature": SKIP_SIGNATURE,
                    }));
                }
                ("model", parts)
            }
            Role::Tool => {
                let id = m.tool_call_id.clone().unwrap_or_default();
                let part = json!({"functionResponse": {
                    "name": names.get(&id).cloned().unwrap_or_default(),
                    "id": id,
                    "response": {"output": m.content},
                }});
                ("user", vec![part])
            }
        };
        if parts.is_empty() {
            continue;
        }
        // Consecutive same-role turns (steering/synthetic user messages,
        // parallel tool results, or tool result followed by user prompt) merge.
        match contents.last_mut() {
            Some(last) if last["role"] == role => {
                if let Some(arr) = last["parts"].as_array_mut() {
                    arr.extend(parts);
                }
            }
            _ => contents.push(json!({"role": role, "parts": parts})),
        }
    }
    let mut request = json!({"contents": contents});
    if !system.is_empty() {
        request["systemInstruction"] = json!({"role": "user", "parts": system});
    }
    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": clean_schema(t.parameters.clone()),
                })
            })
            .collect();
        request["tools"] = json!([{"functionDeclarations": decls}]);
    }
    let mut gen = json!({});
    if let Some(n) = req.max_tokens {
        gen["maxOutputTokens"] = json!(n);
    }
    if let Some(t) = req.temperature {
        gen["temperature"] = json!(t);
    }
    if let Some(budget) = crate::thinking_budget(req.reasoning_effort.as_deref()) {
        gen["thinkingConfig"] = json!({"thinkingBudget": budget});
    }
    if gen.as_object().is_some_and(|o| !o.is_empty()) {
        request["generationConfig"] = gen;
    }
    let mut b = json!({"model": req.model, "userAgent": "antigravity", "request": request});
    if let Some(p) = project.filter(|p| !p.is_empty()) {
        b["project"] = json!(p);
    }
    b
}

/// The API is a protobuf behind JSON: any key outside its `Schema` message
/// (`$ref`, `const`, `exclusiveMinimum`, `propertyNames`, a list in `type`…)
/// is a 400 for the whole turn, so one MCP server with a rich schema (rea:
/// 1,100+ such keys) broke every request. `$ref`s are inlined from the root's
/// `$defs`/`definitions`, then only known keys are kept.
fn clean_schema(v: Value) -> Value {
    let defs = v
        .get("$defs")
        .or_else(|| v.get("definitions"))
        .cloned()
        .unwrap_or(Value::Null);
    strip_schema(inline_refs(v, &defs, 0))
}

/// Replaces `{"$ref": "#/$defs/X"}` with the definition. A cycle or an
/// unknown target becomes an empty schema (any value).
// ponytail: depth 8 caps recursive types; deeper levels accept any value.
fn inline_refs(v: Value, defs: &Value, depth: u8) -> Value {
    match v {
        Value::Object(mut o) => {
            if let Some(Value::String(r)) = o.remove("$ref") {
                let name = r.rsplit('/').next().unwrap_or_default();
                return match defs.get(name) {
                    Some(d) if depth < 8 => inline_refs(d.clone(), defs, depth + 1),
                    _ => Value::Object(Default::default()),
                };
            }
            for x in o.values_mut() {
                *x = inline_refs(x.take(), defs, depth);
            }
            Value::Object(o)
        }
        Value::Array(a) => {
            Value::Array(a.into_iter().map(|x| inline_refs(x, defs, depth)).collect())
        }
        other => other,
    }
}

/// Fields of the Gemini `Schema` message that pass through unchanged.
const SCHEMA_KEYS: &[&str] = &[
    "type",
    "format",
    "title",
    "description",
    "nullable",
    "enum",
    "required",
    "minItems",
    "maxItems",
    "minProperties",
    "maxProperties",
    "minLength",
    "maxLength",
    "pattern",
    "example",
    "default",
    "minimum",
    "maximum",
    "propertyOrdering",
];

/// Keeps only what the API accepts; a dropped constraint only loosens the
/// schema, it never rejects a call the tool would take.
fn strip_schema(v: Value) -> Value {
    let Value::Object(o) = v else { return v };
    let mut out = serde_json::Map::new();
    for (k, x) in o {
        match (k.as_str(), x) {
            // property names are the tool's own words: only their schemas are cleaned
            ("properties", Value::Object(ps)) => {
                let ps = ps.into_iter().map(|(n, s)| (n, strip_schema(s)));
                out.insert(k, Value::Object(ps.collect()));
            }
            ("items", Value::Array(mut a)) if !a.is_empty() => {
                out.insert(k, strip_schema(a.swap_remove(0)));
            }
            ("items", x) => {
                out.insert(k, strip_schema(x));
            }
            ("anyOf" | "oneOf", Value::Array(a)) => {
                out.insert(k, Value::Array(a.into_iter().map(strip_schema).collect()));
            }
            ("type", Value::Array(ts)) => {
                if let Some(t) = ts.into_iter().find(|t| t != "null") {
                    out.insert(k, t);
                }
            }
            ("const", x @ Value::String(_)) => {
                out.entry("enum").or_insert(json!([x]));
            }
            ("exclusiveMinimum", x @ Value::Number(_)) => {
                out.entry("minimum").or_insert(x);
            }
            ("exclusiveMaximum", x @ Value::Number(_)) => {
                out.entry("maximum").or_insert(x);
            }
            (_, x) if SCHEMA_KEYS.contains(&k.as_str()) => {
                out.insert(k, x);
            }
            _ => {}
        }
    }
    Value::Object(out)
}

pub(crate) fn complete(client: &Client, req: &ChatRequest, cancel: &Cancel) -> Result<Completion> {
    let mut out = Completion {
        text: String::new(),
        reasoning: None,
        usage: None,
        finish_reason: None,
        tool_calls: Vec::new(),
        thinking_blocks: Vec::new(),
    };
    stream(client, req, cancel, &mut |e| match e {
        StreamEvent::Delta(d) => out.text.push_str(&d),
        StreamEvent::Reasoning(r) => out.reasoning.get_or_insert_with(String::new).push_str(&r),
        StreamEvent::ThinkingBlocks(b) => out.thinking_blocks = b,
        StreamEvent::ToolCalls(c) => out.tool_calls = c,
        StreamEvent::Done { usage, stop_reason } => {
            out.usage = usage;
            out.finish_reason = stop_reason;
        }
    })?;
    Ok(out)
}

pub(crate) fn stream(
    client: &Client,
    req: &ChatRequest,
    cancel: &Cancel,
    on_event: &mut impl FnMut(StreamEvent),
) -> Result<()> {
    let project = client
        .config()
        .oauth
        .as_ref()
        .and_then(|c| c.account_id.as_deref());
    let resp = client.post_stream(PATH, &body(req, project), cancel)?;
    let mut state = GeminiStream::default();
    crate::stream::for_each_data(resp, cancel, |data| state.feed(data, on_event))?;
    state.finish(on_event)
}

#[derive(Default)]
pub(crate) struct GeminiStream {
    calls: Vec<ToolCall>,
    usage: Option<Usage>,
    finish_reason: Option<String>,
    seen: usize,
}

impl GeminiStream {
    pub(crate) fn feed(&mut self, data: &str, on: &mut impl FnMut(StreamEvent)) -> Result<bool> {
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return Ok(false);
        };
        self.seen += 1;
        let r = v.get("response").unwrap_or(&v);
        if let Some(e) = r.get("error") {
            if e.get("message").is_none() {
                return Err(ProviderError::Malformed("erro do antigravity".into()));
            }
            return Err(crate::stream::stream_error(e));
        }
        if let Some(f) = r["candidates"][0]["finishReason"].as_str() {
            self.finish_reason = Some(f.to_string());
        }
        for part in r["candidates"][0]["content"]["parts"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(f) = part.get("functionCall") {
                let n = self.calls.len();
                self.calls.push(ToolCall {
                    id: f["id"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| crate::stream::fallback_call_id(n)),
                    name: f["name"].as_str().unwrap_or_default().to_string(),
                    arguments: f.get("args").unwrap_or(&json!({})).to_string(),
                });
            } else if let Some(t) = part["text"].as_str().filter(|t| !t.is_empty()) {
                on(if part["thought"] == true {
                    StreamEvent::Reasoning(t.to_string())
                } else {
                    StreamEvent::Delta(t.to_string())
                });
            }
        }
        if let Some(u) = r.get("usageMetadata") {
            let prompt = u["promptTokenCount"].as_u64().unwrap_or(0);
            let total = u["totalTokenCount"].as_u64().unwrap_or(0);
            let cached = u["cachedContentTokenCount"].as_u64().unwrap_or(0);
            self.usage = Some(Usage {
                prompt_tokens: prompt,
                completion_tokens: total.saturating_sub(prompt),
                total_tokens: total,
                cache_read_tokens: cached,
                cache_write_tokens: 0,
                estimated: false,
            });
        }
        Ok(false)
    }

    pub(crate) fn finish(self, on: &mut impl FnMut(StreamEvent)) -> Result<()> {
        if self.seen == 0 {
            return Err(ProviderError::Malformed(
                "o stream do antigravity terminou sem nenhum evento".into(),
            ));
        }
        if self.finish_reason.is_none() {
            return Err(ProviderError::Transport(crate::stream::CUT.into()));
        }
        if !self.calls.is_empty() {
            on(StreamEvent::ToolCalls(self.calls));
        }
        on(StreamEvent::Done {
            usage: self.usage,
            stop_reason: self.finish_reason,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatMessage, ToolDef};

    #[test]
    fn a_tool_round_trip_becomes_gemini_contents() {
        let call = ToolCall {
            id: "c1".into(),
            name: "shell".into(),
            arguments: r#"{"cmd":"echo hi"}"#.into(),
        };
        let req = ChatRequest::new(
            "gemini-4-hydrogen-medium",
            vec![
                ChatMessage::system("sys"),
                ChatMessage::user("oi"),
                ChatMessage::assistant("", vec![call]),
                ChatMessage::tool("c1", "hi"),
            ],
        )
        .tools(vec![ToolDef {
            name: "shell".into(),
            description: "d".into(),
            parameters: json!({"$schema": "x", "type": "object",
                "properties": {"a": {"type": ["string", "null"]}}}),
        }]);
        let b = body(&req, Some("proj"));
        assert_eq!(b["project"], "proj");
        let r = &b["request"];
        assert_eq!(r["systemInstruction"]["parts"][0]["text"], "sys");
        let fc = &r["contents"][1]["parts"][0];
        assert_eq!(fc["functionCall"]["args"]["cmd"], "echo hi");
        assert_eq!(fc["thoughtSignature"], SKIP_SIGNATURE);
        assert_eq!(
            r["contents"][2]["parts"][0]["functionResponse"]["name"],
            "shell"
        );
        let p = &r["tools"][0]["functionDeclarations"][0]["parameters"];
        assert!(p.get("$schema").is_none());
        assert_eq!(p["properties"]["a"]["type"], "string");
    }

    #[test]
    fn mcp_schemas_with_refs_are_inlined_for_gemini() {
        let s = clean_schema(json!({
            "type": "object",
            "$defs": {"Addr": {"type": "string", "examples": ["0x1"]},
                      "Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}}},
            "properties": {"at": {"$ref": "#/$defs/Addr"}, "tree": {"$ref": "#/$defs/Node"}}
        }));
        assert!(s.get("$defs").is_none());
        assert_eq!(s["properties"]["at"], json!({"type": "string"}));
        // a recursive type ends in an empty schema instead of looping
        assert!(!s.to_string().contains("$ref"));
    }

    #[test]
    fn json_schema_keys_gemini_rejects_are_dropped_or_mapped() {
        // the keys the API named in its 400 for the rea MCP server
        let s = clean_schema(json!({
            "type": "object",
            "propertyNames": {"pattern": "^[a-z]+$"},
            "dependentRequired": {"a": ["b"]},
            "additionalProperties": false,
            "properties": {
                "const": {"type": "string"},
                "mode": {"oneOf": [{"const": "fast"}, {"const": 2}]},
                "n": {"type": "integer", "exclusiveMinimum": 0},
                "xs": {"type": "array", "items": [{"type": "string"}]}
            }
        }));
        let text = s.to_string();
        for bad in [
            "propertyNames",
            "dependentRequired",
            "additionalProperties",
            "exclusiveMinimum",
            "\"const\":\"",
            "\"const\":2",
        ] {
            assert!(!text.contains(bad), "{bad} left in {text}");
        }
        // a property literally named `const` is the tool's, not a keyword
        assert_eq!(s["properties"]["const"], json!({"type": "string"}));
        assert_eq!(
            s["properties"]["mode"]["oneOf"][0],
            json!({"enum": ["fast"]})
        );
        assert_eq!(s["properties"]["n"]["minimum"], 0);
        assert_eq!(s["properties"]["xs"]["items"], json!({"type": "string"}));
    }

    #[test]
    fn sse_becomes_text_reasoning_calls_and_usage() {
        let mut st = GeminiStream::default();
        let mut ev = Vec::new();
        for d in [
            r#"{"response":{"candidates":[{"content":{"parts":[{"thought":true,"text":"hm"}]}}]}}"#,
            r#"{"response":{"candidates":[{"content":{"parts":[{"text":"Olá"},{"functionCall":{"name":"glob","args":{"p":"*"},"id":"x"},"thoughtSignature":"s"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":3,"totalTokenCount":10}}}"#,
        ] {
            st.feed(d, &mut |e| ev.push(e)).unwrap();
        }
        st.finish(&mut |e| ev.push(e)).unwrap();
        assert_eq!(ev[0], StreamEvent::Reasoning("hm".into()));
        assert_eq!(ev[1], StreamEvent::Delta("Olá".into()));
        let StreamEvent::ToolCalls(c) = &ev[2] else {
            panic!()
        };
        assert_eq!(
            (c[0].id.as_str(), c[0].arguments.as_str()),
            ("x", r#"{"p":"*"}"#)
        );
        assert!(
            matches!(&ev[3], StreamEvent::Done { usage: Some(u), stop_reason: Some(s) } if u.completion_tokens == 7 && s == "STOP")
        );
    }

    #[test]
    fn a_stream_without_finish_reason_is_cut_and_errors_are_typed() {
        let mut st = GeminiStream::default();
        let mut ev = Vec::new();
        st.feed(
            r#"{"response":{"candidates":[{"content":{"parts":[{"text":"meio"}]}}]}}"#,
            &mut |e| ev.push(e),
        )
        .unwrap();
        assert!(matches!(
            st.finish(&mut |e| ev.push(e)),
            Err(ProviderError::Transport(ref m)) if m == crate::stream::CUT
        ));
        let mut st = GeminiStream::default();
        let e = st
            .feed(
                r#"{"error":{"code":503,"message":"overloaded","status":"UNAVAILABLE"}}"#,
                &mut |_| {},
            )
            .unwrap_err();
        assert!(matches!(e, ProviderError::Http { status: 503, .. }));
        assert!(crate::is_cut_off("MAX_TOKENS"));
    }

    #[test]
    fn consecutive_user_and_tool_turns_merge_and_non_object_args_become_empty_object() {
        let req = ChatRequest::new(
            "gemini-4-hydrogen-medium",
            vec![
                ChatMessage::synthetic_user("resumo"),
                ChatMessage::user("primeira pergunta"),
                ChatMessage::assistant(
                    "",
                    vec![
                        ToolCall {
                            id: "c1".into(),
                            name: "t_arr".into(),
                            arguments: "[1, 2, 3]".into(),
                        },
                        ToolCall {
                            id: "c2".into(),
                            name: "t_str".into(),
                            arguments: "\"hello\"".into(),
                        },
                        ToolCall {
                            id: "c3".into(),
                            name: "t_bad".into(),
                            arguments: "not json".into(),
                        },
                    ],
                ),
                ChatMessage::tool("c1", "r1"),
                ChatMessage::tool("c2", "r2"),
                ChatMessage::tool("c3", "r3"),
                ChatMessage::synthetic_user("contexto extra"),
                ChatMessage::user("siga"),
            ],
        );
        let b = body(&req, None);
        let contents = b["request"]["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3, "must alternate user/model/user: {b}");
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[0]["parts"].as_array().unwrap().len(), 2);
        assert_eq!(contents[0]["parts"][0]["text"], "resumo");
        assert_eq!(contents[0]["parts"][1]["text"], "primeira pergunta");

        assert_eq!(contents[1]["role"], "model");
        let model_parts = contents[1]["parts"].as_array().unwrap();
        assert!(model_parts.len() >= 3);
        for part in &model_parts[..3] {
            assert_eq!(part["functionCall"]["args"], json!({}));
        }

        assert_eq!(contents[2]["role"], "user");
        let last_parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(last_parts.len(), 5);
        assert_eq!(last_parts[0]["functionResponse"]["id"], "c1");
        assert_eq!(last_parts[1]["functionResponse"]["id"], "c2");
        assert_eq!(last_parts[2]["functionResponse"]["id"], "c3");
        assert_eq!(last_parts[3]["text"], "contexto extra");
        assert_eq!(last_parts[4]["text"], "siga");
    }
}
