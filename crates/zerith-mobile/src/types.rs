//! Wire types of the mobile protocol (docs/mobile-protocol.md): events, the
//! turn report, the turn state and the error envelope. Everything is
//! camelCase JSON.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// Protocol version advertised by `/v1/health` and `/v1/bootstrap`.
pub const PROTOCOL_VERSION: u32 = 1;
/// Server name advertised in health/bootstrap.
pub const SERVER_NAME: &str = "Zerith";
/// Maximum JSON body accepted by the local API (contract: 4 MiB).
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// The `done` payload (and the `report` of `GET /v1/turns/:id`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoneReport {
    pub turn_id: String,
    pub session_id: String,
    pub message_id: Option<i64>,
    pub user_message_id: Option<i64>,
    pub text: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub saved_tokens: u64,
    pub model_used: Option<String>,
    pub account_id: Option<String>,
    pub stop_reason: String,
}

/// Lifecycle of a turn, as exposed by `GET /v1/turns/:id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnState {
    Running,
    Done,
    Cancelled,
    Failed,
}

impl TurnState {
    pub fn as_str(self) -> &'static str {
        match self {
            TurnState::Running => "running",
            TurnState::Done => "done",
            TurnState::Cancelled => "cancelled",
            TurnState::Failed => "failed",
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, TurnState::Running)
    }
}

/// Event type names that terminate a turn's stream. Exactly one of them is
/// published per turn.
pub const TERMINAL_KINDS: [&str; 3] = ["done", "failed", "cancelled"];

pub fn is_terminal_kind(kind: &str) -> bool {
    TERMINAL_KINDS.contains(&kind)
}

/// One event as stored in the local buffer: `seq` is the local 1-based
/// sequence; `kind` is the SSE `event:` name; `data` is serialized as the SSE
/// `data:` JSON and posted to the gateway.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub kind: String,
    pub data: Value,
}

impl Event {
    /// `id: <seq>\nevent: <type>\ndata: <json>\n\n` — one complete SSE frame.
    pub fn to_sse(&self) -> String {
        let data = serde_json::to_string(&self.data).unwrap_or_else(|_| "null".to_string());
        format!("id: {}\nevent: {}\ndata: {}\n\n", self.seq, self.kind, data)
    }
}

/// One event as published to the gateway: `{turnId, type, data}`.
impl Event {
    pub fn gateway_body(&self, turn_id: &str) -> Value {
        json!({"turnId": turn_id, "type": self.kind, "data": self.data})
    }
}

/// An error response: `{"error": "...", "code": "snake_case", ...extra}`.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiError {
    pub status: u16,
    pub code: &'static str,
    pub error: String,
    pub extra: Option<Map<String, Value>>,
}

impl ApiError {
    pub fn new(status: u16, code: &'static str, error: impl Into<String>) -> Self {
        Self {
            status,
            code,
            error: error.into(),
            extra: None,
        }
    }

    pub fn bad_request(error: impl Into<String>) -> Self {
        Self::new(400, "bad_request", error)
    }

    pub fn not_found(error: impl Into<String>) -> Self {
        Self::new(404, "not_found", error)
    }

    pub fn stream_not_found(error: impl Into<String>) -> Self {
        Self::new(404, "stream_not_found", error)
    }

    pub fn gateway_unavailable(error: impl Into<String>) -> Self {
        Self::new(503, "gateway_unavailable", error)
    }

    pub fn with_extra(mut self, key: &str, value: Value) -> Self {
        self.extra
            .get_or_insert_with(Map::new)
            .insert(key.to_string(), value);
        self
    }

    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("error".into(), Value::String(self.error.clone()));
        map.insert("code".into(), Value::String(self.code.to_string()));
        if let Some(extra) = &self.extra {
            for (k, v) in extra {
                map.insert(k.clone(), v.clone());
            }
        }
        Value::Object(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_frame_has_id_event_and_compact_json_data() {
        let ev = Event {
            seq: 7,
            kind: "delta".into(),
            data: json!({"text": "olá\nmundo"}),
        };
        let frame = ev.to_sse();
        assert!(frame.starts_with("id: 7\nevent: delta\ndata: {"), "{frame}");
        assert!(frame.ends_with("\n\n"));
        // The data is one physical line: newlines are escaped inside the JSON.
        let data_line = frame.lines().find(|l| l.starts_with("data: ")).unwrap();
        assert_eq!(data_line, r#"data: {"text":"olá\nmundo"}"#);
    }

    #[test]
    fn done_report_serializes_in_camel_case_with_every_contract_field() {
        let report = DoneReport {
            turn_id: "abc".into(),
            session_id: "s1".into(),
            message_id: Some(42),
            user_message_id: Some(41),
            text: "pronto".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            cache_read_tokens: 1,
            cache_write_tokens: 2,
            saved_tokens: 3,
            model_used: Some("claude-opus-5-5".into()),
            account_id: Some("claude".into()),
            stop_reason: "done".into(),
        };
        let v = serde_json::to_value(&report).unwrap();
        for key in [
            "turnId",
            "sessionId",
            "messageId",
            "userMessageId",
            "text",
            "promptTokens",
            "completionTokens",
            "cacheReadTokens",
            "cacheWriteTokens",
            "savedTokens",
            "modelUsed",
            "accountId",
            "stopReason",
        ] {
            assert!(v.get(key).is_some(), "campo {key} ausente: {v}");
        }
        assert_eq!(v["turnId"], "abc");
        assert_eq!(v["messageId"], 42);
        assert!(v.get("turn_id").is_none());
    }

    #[test]
    fn error_envelope_carries_code_and_extras() {
        let e = ApiError::new(409, "turn_in_progress", "já existe um turno")
            .with_extra("activeTurnId", json!("t1"));
        let v = e.to_json();
        assert_eq!(v["code"], "turn_in_progress");
        assert_eq!(v["error"], "já existe um turno");
        assert_eq!(v["activeTurnId"], "t1");
        assert_eq!(ApiError::bad_request("x").status, 400);
        assert_eq!(ApiError::stream_not_found("x").code, "stream_not_found");
    }

    #[test]
    fn terminal_kinds_are_recognised() {
        for k in ["done", "failed", "cancelled"] {
            assert!(is_terminal_kind(k));
        }
        for k in ["delta", "approval", "question", "steered", "Done", "error"] {
            assert!(!is_terminal_kind(k), "{k}");
        }
    }
}
