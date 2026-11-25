//! Secret redaction. Every log line, error message and tool result passes through [`redact`].
//!
//! Providers register their secrets (and patterns that look like secrets) when they are created.

use std::sync::{LazyLock, RwLock};

use regex::Regex;

pub const PLACEHOLDER: &str = "<secret>";

static SECRETS: LazyLock<RwLock<Vec<String>>> = LazyLock::new(|| RwLock::new(Vec::new()));
static PATTERNS: LazyLock<RwLock<Vec<Regex>>> = LazyLock::new(|| RwLock::new(Vec::new()));

/// Registers a literal secret. Very short values are ignored so redaction cannot mangle ordinary text.
pub fn register_secret(secret: &str) {
    let secret = secret.trim();
    if secret.len() < 8 {
        return;
    }
    let mut secrets = SECRETS.write().unwrap_or_else(|e| e.into_inner());
    for variant in [secret.to_string(), percent_encode(secret)] {
        if !secrets.contains(&variant) {
            secrets.push(variant);
        }
    }
    // Longest first so a secret that contains another is replaced whole.
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
}

/// Registers a regular expression whose matches are always treated as secrets.
pub fn register_pattern(pattern: &str) {
    let Ok(re) = Regex::new(pattern) else {
        return;
    };
    let mut patterns = PATTERNS.write().unwrap_or_else(|e| e.into_inner());
    if !patterns.iter().any(|p| p.as_str() == re.as_str()) {
        patterns.push(re);
    }
}

/// Returns `input` with every registered secret and secret pattern replaced by `<secret>`.
pub fn redact(input: &str) -> String {
    let mut out = input.to_string();
    {
        let secrets = SECRETS.read().unwrap_or_else(|e| e.into_inner());
        for secret in secrets.iter() {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), PLACEHOLDER);
            }
        }
    }
    let patterns = PATTERNS.read().unwrap_or_else(|e| e.into_inner());
    for re in patterns.iter() {
        if re.is_match(&out) {
            out = re.replace_all(&out, PLACEHOLDER).into_owned();
        }
    }
    out
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_registered_secret_and_encoded_form() {
        register_secret("s3cr3t:value-with-colon");
        let text = "url https://x/bots3cr3t:value-with-colon/get and s3cr3t%3Avalue-with-colon";
        let out = redact(text);
        assert!(!out.contains("s3cr3t"), "{out}");
        assert_eq!(out.matches(PLACEHOLDER).count(), 2);
    }

    #[test]
    fn redacts_patterns() {
        register_pattern(r"\d+:[A-Za-z0-9_-]{30,}");
        let out = redact("token 123456:ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef1234 end");
        assert_eq!(out, "token <secret> end");
    }

    #[test]
    fn ignores_short_secrets() {
        register_secret("abc");
        assert_eq!(redact("abc"), "abc");
    }
}
