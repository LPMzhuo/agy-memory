//! Unified privacy and secret redaction pipeline plus token estimation.
//!
//! Replaces `codex_secrets::redact_secrets` with a standalone, zero-external-service
//! redaction pass aligned with `agy-memory` design spec §7.4.

use regex::{Captures, Regex};
use std::sync::LazyLock;

pub const REDACTED_SECRET: &str = "[REDACTED_SECRET]";
pub const REDACTED_PRIVATE: &str = "[REDACTED_PRIVATE]";

static AGY_CONTEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<agy-memory-context\b[^>]*>.*?</agy-memory-context>")
        .expect("valid agy-memory-context regex")
});

static PRIVATE_BLOCK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<private\b[^>]*>.*?</private>").expect("valid private block regex")
});

static PEM_PRIVATE_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
        .expect("valid PEM private key regex")
});

static ANTHROPIC_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bsk-ant-[A-Za-z0-9_-]{16,}").expect("valid Anthropic key regex")
});

static OPENAI_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,}")
        .expect("valid OpenAI key regex")
});

static GOOGLE_API_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bAIza[0-9A-Za-z_-]{30,}").expect("valid Google API key regex"));

static GITHUB_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})")
        .expect("valid GitHub token regex")
});

static AWS_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").expect("valid AWS key regex"));

static BEARER_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(Bearer\s+)([A-Za-z0-9._~+/=-]{16,})").expect("valid Bearer token regex")
});

static RAW_JWT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}")
        .expect("valid JWT regex")
});

static URL_BASIC_AUTH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(https?://)([^/\s:@]+:[^/\s@]+)@").expect("valid URL basic auth regex")
});

static CREDENTIAL_ASSIGN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(["']?\b(?:password|passwd|pwd|secret|api[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|private[_-]?key|client[_-]?secret|token)\b["']?\s*[:=]\s*)(\[REDACTED_(?:SECRET|PRIVATE)\]|"[^"\n]{3,}"|'[^'\n]{3,}'|[^\s"',;}{)\]]{4,})"#,
    )
    .expect("valid credential assignment regex")
});

fn is_safe_placeholder_value(raw_val: &str) -> bool {
    let is_quoted = (raw_val.starts_with('"') && raw_val.ends_with('"'))
        || (raw_val.starts_with('\'') && raw_val.ends_with('\''));
    let trimmed = raw_val.trim().trim_matches(|c| c == '"' || c == '\'');
    if trimmed == REDACTED_SECRET || trimmed == REDACTED_PRIVATE {
        return true;
    }
    if !is_quoted
        && ((trimmed.contains('<') && trimmed.contains('>')) || trimmed.starts_with("std::"))
    {
        return true;
    }
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "true"
            | "false"
            | "null"
            | "none"
            | "nil"
            | "undefined"
            | "string"
            | "str"
            | "option"
            | "bool"
            | "usize"
            | "number"
            | "empty"
            | "redacted"
            | "<redacted>"
            | "[redacted]"
            | "changeme"
            | "example"
            | "placeholder"
    )
}

/// Applies the full `agy-memory` privacy and secret redaction pipeline.
///
/// Operations are strictly idempotent (`redact_text(&redact_text(s)) == redact_text(s)`):
/// 1. Strips `<agy-memory-context>...</agy-memory-context>` blocks completely.
/// 2. Replaces `<private>...</private>` blocks with `[REDACTED_PRIVATE]`.
/// 3. Replaces PEM private keys, API keys (OpenAI, Anthropic, Google, GitHub, AWS),
///    Bearer tokens, JWTs, URL basic-auth credentials, and credential key/value
///    assignments with `[REDACTED_SECRET]`.
pub fn redact_text(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }

    let step1 = AGY_CONTEXT_RE.replace_all(input, "");
    let step2 = PRIVATE_BLOCK_RE.replace_all(&step1, REDACTED_PRIVATE);
    let step3 = PEM_PRIVATE_KEY_RE.replace_all(&step2, REDACTED_SECRET);
    let step4 = ANTHROPIC_KEY_RE.replace_all(&step3, REDACTED_SECRET);
    let step5 = OPENAI_KEY_RE.replace_all(&step4, REDACTED_SECRET);
    let step6 = GOOGLE_API_KEY_RE.replace_all(&step5, REDACTED_SECRET);
    let step7 = GITHUB_TOKEN_RE.replace_all(&step6, REDACTED_SECRET);
    let step8 = AWS_KEY_RE.replace_all(&step7, REDACTED_SECRET);
    let step9 = BEARER_TOKEN_RE.replace_all(&step8, |caps: &Captures<'_>| {
        let prefix = &caps[1];
        let val = &caps[2];
        if val == REDACTED_SECRET {
            caps[0].to_string()
        } else {
            format!("{prefix}{REDACTED_SECRET}")
        }
    });
    let step10 = RAW_JWT_RE.replace_all(&step9, REDACTED_SECRET);
    let step11 = URL_BASIC_AUTH_RE.replace_all(&step10, |caps: &Captures<'_>| {
        format!("{}{REDACTED_SECRET}@", &caps[1])
    });
    let step12 = CREDENTIAL_ASSIGN_RE.replace_all(&step11, |caps: &Captures<'_>| {
        let prefix = &caps[1];
        let raw_val = &caps[2];
        if is_safe_placeholder_value(raw_val) {
            return caps[0].to_string();
        }
        if raw_val.starts_with('"') && raw_val.ends_with('"') {
            format!("{prefix}\"{REDACTED_SECRET}\"")
        } else if raw_val.starts_with('\'') && raw_val.ends_with('\'') {
            format!("{prefix}'{REDACTED_SECRET}'")
        } else {
            format!("{prefix}{REDACTED_SECRET}")
        }
    });

    step12.into_owned()
}

/// Returns `true` if `input` contains any secret, `<private>` block, or
/// `<agy-memory-context>` block that `redact_text` would modify.
pub fn contains_redacted_targets(input: &str) -> bool {
    redact_text(input) != input
}

/// Estimates LLM token count for mixed English and CJK text without external
/// tokenizer models.
///
/// Uses ~4 ASCII chars per token and ~1.5 non-ASCII chars per token (~0.67 tokens/char),
/// closely matching the design spec's budget ratios (~3.5 chars/token for bilingual text).
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut ascii = 0usize;
    let mut non_ascii = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    let ascii_tokens = ascii.div_ceil(4);
    let non_ascii_tokens = non_ascii.saturating_mul(2).div_ceil(3);
    (ascii_tokens + non_ascii_tokens).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_agy_memory_context_and_redacts_private_blocks() {
        let input = "Before\n<agy-memory-context>\nv1\nsecret memory loop\n</agy-memory-context>\nMiddle <private>my SSN 123-45-6789</private> After";
        let out = redact_text(input);
        assert!(!out.contains("secret memory loop"));
        assert!(!out.contains("<agy-memory-context>"));
        assert!(!out.contains("123-45-6789"));
        assert!(out.contains("Middle [REDACTED_PRIVATE] After"));
        assert_eq!(redact_text(&out), out, "redaction must be idempotent");
    }

    #[test]
    fn redacts_all_supported_secret_patterns() {
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA123456\n-----END RSA PRIVATE KEY-----";
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let sample = format!(
            "openai=sk-proj-abcdefghijklmnopqrstuvwxyz123456\n\
             anthropic=sk-ant-api03-abcdefghijklmnopqrstuvwx\n\
             google=AIzaSyA1234567890abcdefghijklmnopqrstuv\n\
             gh1=ghp_1234567890abcdefghijklmnopqrstuv\n\
             gh2=gho_1234567890abcdefghijklmnopqrstuv\n\
             gh3=github_pat_11AAAAAA_1234567890abcdefghij\n\
             aws=AKIAIOSFODNN7EXAMPLE\n\
             auth=Bearer {jwt}\n\
             raw_jwt={jwt}\n\
             url=https://alice:hunter2@git.example.com/repo.git\n\
             password=superSecretValue99\n\
             \"api_key\": \"my-custom-secret-key\"\n\
             {pem}"
        );

        let out = redact_text(&sample);
        for forbidden in [
            "sk-proj-",
            "sk-ant-",
            "AIzaSy",
            "ghp_1234",
            "gho_1234",
            "github_pat_",
            "AKIAIOSFODNN7EXAMPLE",
            "eyJhbGciOi",
            "alice:hunter2",
            "superSecretValue99",
            "my-custom-secret-key",
            "MIIEpAIBAAKCAQEA",
        ] {
            assert!(
                !out.contains(forbidden),
                "expected `{forbidden}` to be redacted in:\n{out}"
            );
        }
        assert!(out.contains(REDACTED_SECRET));
        assert!(out.contains("\"api_key\": \"[REDACTED_SECRET]\""));
        assert!(out.contains("https://[REDACTED_SECRET]@git.example.com/repo.git"));
        assert_eq!(redact_text(&out), out, "redaction must be idempotent");
    }

    #[test]
    fn preserves_safe_code_literals_and_non_secrets() {
        let input = "struct Config { token: Option<String>, password: bool }\nlet secret = None;\n";
        let out = redact_text(input);
        assert_eq!(out, input);
        assert!(!contains_redacted_targets(input));
    }

    #[test]
    fn estimates_tokens_for_english_and_cjk() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens(&"a".repeat(3500)), 875);
        assert_eq!(estimate_tokens("中文记忆系统测试"), 6);
    }
}
