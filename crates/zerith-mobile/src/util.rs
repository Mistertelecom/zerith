//! Pure helpers shared by the API, the engine and the gateway connector:
//! clocks, ids, base64url, text shaping, percent-decoding and the pairing deep
//! link. Nothing here does I/O.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch (the unit of every timestamp in the
/// mobile protocol).
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `len` random bytes, or an all-zero buffer if the OS entropy source fails
/// (practically never; the ids are turn identifiers, not secrets).
fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    if getrandom::getrandom(&mut buf).is_err() {
        // Fall back to a clock mix so an entropy failure does not panic a turn.
        let mut x = now_ms() as u64 ^ 0x9E37_79B9_7F4A_7C15;
        for b in buf.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x & 0xff) as u8;
        }
    }
    buf
}

/// Random lowercase hex id (32 chars for 16 bytes), the shape of a `turnId`.
pub fn random_hex(bytes: usize) -> String {
    let mut out = String::with_capacity(bytes * 2);
    for b in random_bytes(bytes) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// A turn id: 32 lowercase hex chars (contract: 24–32 random hex chars).
pub fn new_turn_id() -> String {
    random_hex(16)
}

/// base64url (RFC 4648 §5) without padding.
pub fn base64url_nopad(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 63) as usize] as char);
        }
    }
    out
}

/// The pairing payload embedded in the deep link:
/// `{"v":1,"url":gatewayUrl,"code":code}` with that exact field order, so the
/// base64url text is stable across implementations.
pub fn pairing_payload(gateway_url: &str, code: &str) -> String {
    let url = serde_json::to_string(gateway_url).unwrap_or_else(|_| "\"\"".to_string());
    let code = serde_json::to_string(code).unwrap_or_else(|_| "\"\"".to_string());
    format!("{{\"v\":1,\"url\":{url},\"code\":{code}}}")
}

/// `zerith://pair?d=<base64url(payload)>`.
pub fn pairing_deep_link(gateway_url: &str, code: &str) -> String {
    let encoded = base64url_nopad(pairing_payload(gateway_url, code).as_bytes());
    format!("zerith://pair?d={encoded}")
}

/// Formats a pairing code as `XXXX-XXXX` (gateway codes are 8 chars from an
/// unambiguous alphabet; anything unexpected is returned upper-cased as-is).
pub fn format_pair_code(code: &str) -> String {
    let alnum: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if alnum.len() == 8 {
        format!("{}-{}", &alnum[..4], &alnum[4..])
    } else if code.trim().is_empty() {
        "--------".to_string()
    } else {
        code.trim().to_ascii_uppercase()
    }
}

/// Cuts `text` to at most `max` chars, ending with `…` when it had to cut.
/// Used for previews and error snippets; never splits a UTF-8 code point.
pub fn ellipsize(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Hard cap without an ellipsis (for payload previews that must fit the relay).
pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

/// First non-empty line of `text`, trimmed.
pub fn first_nonempty_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

/// Session preview: first non-empty line, at most 160 chars, `…` when cut.
pub fn session_preview(text: &str) -> String {
    ellipsize(first_nonempty_line(text), 160)
}

/// Automatic title from the first user message: first non-empty line, at
/// most `max` chars (60 in the protocol), trimmed.
pub fn auto_title(text: &str, max: usize) -> String {
    let line = first_nonempty_line(text);
    let cut: String = line.chars().take(max).collect();
    cut.trim_end().to_string()
}

/// Whether a session title is one of the placeholder titles that the first
/// user message replaces ("Nova conversa", "untitled", empty).
pub fn is_placeholder_title(title: &str) -> bool {
    let t = title.trim();
    t.is_empty() || t.eq_ignore_ascii_case("nova conversa") || t.eq_ignore_ascii_case("untitled")
}

/// Percent-decoding for query-string values (`+` is a space, `%XX` a byte).
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_val(bytes[i + 1]);
                let lo = hex_val(bytes[i + 2]);
                match (hi, lo) {
                    (Some(h), Some(l)) => {
                        out.push((h << 4) | l);
                        i += 3;
                    }
                    _ => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// A redacted `Debug` for anything carrying a bearer token.
pub fn redact_secret(s: &str) -> String {
    if s.len() <= 8 {
        "***".to_string()
    } else {
        format!("{}…***", &s.chars().take(2).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_has_no_padding_and_is_url_safe() {
        assert_eq!(base64url_nopad(b""), "");
        assert_eq!(base64url_nopad(b"f"), "Zg");
        assert_eq!(base64url_nopad(b"fo"), "Zm8");
        assert_eq!(base64url_nopad(b"foo"), "Zm9v");
        assert_eq!(base64url_nopad(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64url_nopad(&[0xfb, 0xff, 0xfe]), "-__-");
        assert!(!base64url_nopad(&[0xff; 40]).contains('='));
    }

    #[test]
    fn deep_link_embeds_the_exact_json_payload() {
        let link = pairing_deep_link("https://pc.example:8443", "ABCD-EFGH");
        let d = link.strip_prefix("zerith://pair?d=").unwrap();
        assert!(d
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_eq!(
            pairing_payload("https://pc.example:8443", "ABCD-EFGH"),
            r#"{"v":1,"url":"https://pc.example:8443","code":"ABCD-EFGH"}"#
        );
        // "eyJ2Ijox..." — the payload always starts with {"v":1,...
        let decoded = base64url_decode(d);
        assert_eq!(
            String::from_utf8(decoded).unwrap(),
            r#"{"v":1,"url":"https://pc.example:8443","code":"ABCD-EFGH"}"#
        );
        // Quotes and backslashes in the URL are escaped, never injected.
        let payload = pairing_payload("https://x/\"a\"\\b", "C");
        let v: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(v["url"], "https://x/\"a\"\\b");
    }

    fn base64url_decode(input: &str) -> Vec<u8> {
        let val = |c: u8| -> u32 {
            match c {
                b'A'..=b'Z' => (c - b'A') as u32,
                b'a'..=b'z' => (c - b'a' + 26) as u32,
                b'0'..=b'9' => (c - b'0' + 52) as u32,
                b'-' => 62,
                b'_' => 63,
                _ => 0,
            }
        };
        let mut out = Vec::new();
        let bytes = input.as_bytes();
        for chunk in bytes.chunks(4) {
            let mut n = 0u32;
            for (i, b) in chunk.iter().enumerate() {
                n |= val(*b) << (18 - 6 * i);
            }
            out.push((n >> 16) as u8);
            if chunk.len() > 2 {
                out.push((n >> 8) as u8);
            }
            if chunk.len() > 3 {
                out.push(n as u8);
            }
        }
        out
    }

    #[test]
    fn codes_are_formatted_with_a_hyphen() {
        assert_eq!(format_pair_code("ABCD-EFGH"), "ABCD-EFGH");
        assert_eq!(format_pair_code("abcdefgh"), "ABCD-EFGH");
        assert_eq!(format_pair_code("ABCD EFGH"), "ABCD-EFGH");
        assert_eq!(format_pair_code(""), "--------");
    }

    #[test]
    fn previews_use_the_first_nonempty_line_and_ellipsize() {
        assert_eq!(
            session_preview("\n  \n  primeira linha  \nsegunda"),
            "primeira linha"
        );
        let long = "á".repeat(200);
        let p = session_preview(&long);
        assert_eq!(p.chars().count(), 160);
        assert!(p.ends_with('…'));
        assert_eq!(session_preview("curta"), "curta");
        assert_eq!(
            auto_title("  \n  Corrija o bug da API agora  \nmais", 60),
            "Corrija o bug da API agora"
        );
        let t = auto_title(&"x".repeat(100), 60);
        assert_eq!(t.chars().count(), 60);
        assert!(is_placeholder_title("Nova conversa"));
        assert!(is_placeholder_title(" untitled "));
        assert!(!is_placeholder_title("Conversa sobre Rust"));
    }

    #[test]
    fn percent_decoding_handles_plus_and_utf8() {
        assert_eq!(percent_decode("ol%C3%A1+mundo%21"), "olá mundo!");
        assert_eq!(percent_decode("sem%20espaco"), "sem espaco");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("a+b"), "a b");
    }

    #[test]
    fn turn_ids_are_32_lowercase_hex_chars_and_unique() {
        let a = new_turn_id();
        let b = new_turn_id();
        assert_eq!(a.len(), 32);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(a, b);
    }
}
