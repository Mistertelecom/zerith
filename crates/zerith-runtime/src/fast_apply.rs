//! Fail-open fast-apply fallback for `edit_file` (`routing.apply_model`).
//!
//! When `edit_file` cannot match `old_string` deterministically, a fast model
//! merges `(current_file, old_string, new_string)` in a single bounded call,
//! avoiding a slow retry turn on the primary reasoning model.

use std::path::Path;

use zerith_core::Settings;
use zerith_providers::{Cancel, ChatMessage, ChatRequest, Client, ProviderConfig, RetryPolicy};

const APPLY_TIMEOUT_MS: u64 = 20_000;

const APPLY_SYSTEM_PROMPT: &str = "\
You are a precise code-merge engine. Apply ONLY the requested change (`old_string` -> `new_string`) \
to the provided `<current_file>`, matching the file's style and leaving every unrelated line \
byte-for-byte untouched.\n\
If the intended location cannot be identified unambiguously, reply with exactly `NO_MATCH`.\n\
Otherwise output ONLY the complete updated file enclosed strictly between `<updated_file>` and \
`</updated_file>` tags, with no markdown fences or extra prose.";

pub(crate) fn apply_edit(
    settings: Option<&Settings>,
    fallback_cfg: &ProviderConfig,
    path: &Path,
    file_text: &str,
    old_string: &str,
    new_string: &str,
    cancel: &Cancel,
) -> std::result::Result<Option<String>, String> {
    let Some(spec) = settings
        .and_then(|s| s.routing.apply_model.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let settings = settings.expect("settings present when spec resolved");
    let (gw, _) = crate::resolve_gateway(settings, spec, fallback_cfg);
    let Some(mut cand) = gw.candidates.into_iter().next() else {
        return Ok(None);
    };
    if cand.model.trim().is_empty() {
        return Ok(None);
    }
    cand.config.timeout_ms = if cand.config.timeout_ms == 0 {
        APPLY_TIMEOUT_MS
    } else {
        cand.config.timeout_ms.min(APPLY_TIMEOUT_MS)
    };
    let client = Client::new(cand.config)
        .map_err(|e| e.to_string())?
        .with_retry(RetryPolicy::none());

    let user = format!(
        "File: {}\n\n<current_file>\n{}\n</current_file>\n\n<old_string>\n{}\n</old_string>\n\n<new_string>\n{}\n</new_string>",
        path.display(),
        file_text,
        old_string,
        new_string
    );
    let req = ChatRequest::new(
        &cand.model,
        vec![
            ChatMessage::system(APPLY_SYSTEM_PROMPT),
            ChatMessage::user(user),
        ],
    )
    .temperature(0.0)
    .max_tokens(16_384);

    let comp = client.complete(&req, cancel).map_err(|e| e.to_string())?;
    Ok(parse_updated_file(&comp.text))
}

fn parse_updated_file(reply: &str) -> Option<String> {
    let trimmed = reply.trim();
    if trimmed.is_empty() || trimmed == "NO_MATCH" {
        return None;
    }
    let start = reply.find("<updated_file>")?;
    let after_open = &reply[start + "<updated_file>".len()..];
    let after_open = after_open
        .strip_prefix("\r\n")
        .or_else(|| after_open.strip_prefix('\n'))
        .unwrap_or(after_open);
    let end = after_open.rfind("</updated_file>")?;
    let inner = &after_open[..end];
    let inner = inner
        .strip_suffix("\r\n")
        .or_else(|| inner.strip_suffix('\n'))
        .unwrap_or(inner);
    Some(inner.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_edit_is_noop_when_apply_model_unset_or_blank() {
        let mut settings = Settings::default();
        let cfg = ProviderConfig::default();
        assert_eq!(
            apply_edit(
                Some(&settings),
                &cfg,
                Path::new("a.rs"),
                "fn a() {}",
                "a",
                "b",
                &Cancel::default(),
            ),
            Ok(None)
        );
        settings.routing.apply_model = Some("   ".into());
        assert_eq!(
            apply_edit(
                Some(&settings),
                &cfg,
                Path::new("a.rs"),
                "fn a() {}",
                "a",
                "b",
                &Cancel::default(),
            ),
            Ok(None)
        );
    }

    #[test]
    fn parse_updated_file_handles_tags_newlines_and_no_match() {
        assert_eq!(parse_updated_file("NO_MATCH"), None);
        assert_eq!(parse_updated_file("no tags here"), None);
        assert_eq!(
            parse_updated_file("<updated_file>\nline1\nline2\n\n</updated_file>").as_deref(),
            Some("line1\nline2\n")
        );
        assert_eq!(
            parse_updated_file("sure:\n<updated_file>\r\na\r\nb\r\n</updated_file>\n").as_deref(),
            Some("a\r\nb")
        );
    }
}
