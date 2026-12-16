//! A credential wrapper that cannot be printed, plus best-effort redaction of
//! free-form text (for example gateway error bodies) before it is displayed.

use std::fmt;

pub const REDACTED: &str = "[REDACTED]";

/// An API key. `Debug` and `Display` never reveal the value.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }

    /// Access the raw value. Only call this where the value is handed to an
    /// HTTP header or a child process environment.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret({REDACTED})")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Remove `secret` (if given) and anything that looks like an API key or a
/// bearer token from `text`.
pub fn redact(text: &str, secret: Option<&Secret>) -> String {
    let mut out = text.to_string();
    if let Some(secret) = secret
        && !secret.0.is_empty()
    {
        out = out.replace(&secret.0, REDACTED);
    }
    redact_key_like(&out)
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'=')
}

/// Masks `sk-…` style keys (8+ token characters) and `Bearer <token>` values.
/// Works on bytes; every cut happens at an ASCII boundary, so the output stays
/// valid UTF-8.
fn redact_key_like(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let at_word_start = i == 0 || !is_token_byte(bytes[i - 1]);
        let rest = &bytes[i..];

        if at_word_start && rest.starts_with(b"sk-") {
            let len = rest[3..].iter().take_while(|b| is_token_byte(**b)).count();
            if len >= 8 {
                out.extend_from_slice(b"sk-");
                out.extend_from_slice(REDACTED.as_bytes());
                i += 3 + len;
                continue;
            }
        }

        if at_word_start && rest.len() >= 7 && rest[..7].eq_ignore_ascii_case(b"bearer ") {
            let len = rest[7..].iter().take_while(|b| is_token_byte(**b)).count();
            if len > 0 {
                out.extend_from_slice(&rest[..7]);
                out.extend_from_slice(REDACTED.as_bytes());
                i += 7 + len;
                continue;
            }
        }

        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| REDACTED.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_display_never_show_value() {
        let s = Secret::new("sk-mock-super-secret-value");
        assert_eq!(format!("{s}"), REDACTED);
        assert_eq!(format!("{s:?}"), "Secret([REDACTED])");
        assert!(!format!("{s:?} {s}").contains("super-secret"));
    }

    #[test]
    fn redacts_exact_secret() {
        let s = Secret::new("mock-token-without-prefix");
        let out = redact("bad key mock-token-without-prefix given", Some(&s));
        assert_eq!(out, "bad key [REDACTED] given");
    }

    #[test]
    fn redacts_sk_style_keys() {
        let out = redact(
            r#"{"error":"Received API Key = sk-abcdefgh1234, Key Hash=x"}"#,
            None,
        );
        assert!(!out.contains("abcdefgh1234"));
        assert!(out.contains("sk-[REDACTED]"));
    }

    #[test]
    fn redacts_bearer_values() {
        let out = redact("Authorization: Bearer abc.def-123", None);
        assert_eq!(out, "Authorization: Bearer [REDACTED]");
        let out = redact("authorization: bearer xyz", None);
        assert_eq!(out, "authorization: bearer [REDACTED]");
    }

    #[test]
    fn leaves_normal_text_alone() {
        let text = "task-runner sk-abc unicode ✓ ok";
        assert_eq!(redact(text, None), text);
        assert_eq!(redact(text, Some(&Secret::new(""))), text);
    }
}
