//! Masking secrets out of text before a model, a log, or a transcript sees it.

use std::borrow::Cow;

use crate::ascii::{contains_ignore_case_bytes, is_assignment_key_char, is_token_char, is_whitespace};
use crate::into_text;

/// What kind of secret a matcher recognized.
///
/// Reported rather than logged: this crate has no host, and the caller that does
/// decides whether a redaction is worth a trace line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    /// A `KEY=value` pair whose key reads as sensitive.
    Assignment,
    /// A recognizable API-token shape.
    Token,
    /// A GitHub token, which has its own length rule.
    GithubToken,
    /// An AWS access key id.
    AwsAccessKey,
    /// Credentials embedded in a URL's authority.
    UrlCredentials,
}

impl SecretKind {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Assignment => "assignment",
            Self::Token => "token",
            Self::GithubToken => "github_token",
            Self::AwsAccessKey => "aws_access_key",
            Self::UrlCredentials => "url_credentials",
        }
    }
}

/// One value that was removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Redaction {
    /// What matched.
    pub kind: SecretKind,
    /// How many bytes were withheld.
    pub bytes: usize,
}

/// Text after masking, plus what was masked out of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Masked<'a> {
    text: Cow<'a, str>,
    redactions: Vec<Redaction>,
}

impl Masked<'_> {
    /// The masked text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// What was removed, in the order it appeared.
    #[must_use]
    pub fn redactions(&self) -> &[Redaction] {
        &self.redactions
    }

    /// Whether anything matched.
    #[must_use]
    pub fn is_modified(&self) -> bool {
        !self.redactions.is_empty()
    }

    /// The masked text, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.text.into_owned()
    }
}

const PLACEHOLDER: &str = "[redacted]";

const SECRET_PREFIXES: [&str; 12] = [
    "OPENAI_API_KEY=",
    "ANTHROPIC_API_KEY=",
    "AI_GATEWAY_API_KEY=",
    "VERCEL_OIDC_TOKEN=",
    "GITHUB_TOKEN=",
    "AWS_SECRET_ACCESS_KEY=",
    "DATABASE_URL=",
    "SECRET_KEY=",
    "API_KEY=",
    "TOKEN=",
    "PASSWORD=",
    "PRIVATE_KEY=",
];

const INLINE_PREFIXES: [&str; 7] = [
    "sk-",
    "sk_live_",
    "pk_live_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "Bearer ",
];

const GITHUB_PREFIXES: [&[u8]; 5] = [b"ghp_", b"gho_", b"ghu_", b"ghs_", b"ghr_"];

const AWS_PREFIXES: [&[u8]; 6] = [b"AKIA", b"ASIA", b"AIDA", b"AGPA", b"AROA", b"ANPA"];

/// Replaces every recognized secret with `[redacted]`.
///
/// Borrows when nothing matched, so the common case costs one scan.
#[must_use]
pub fn mask_secrets(text: &str) -> Masked<'_> {
    let bytes = text.as_bytes();
    let mut redactions = Vec::new();
    let mut out: Vec<u8> = Vec::new();
    let mut index = 0;

    while index < bytes.len() {
        match find_secret_span(bytes, index) {
            Some(span) => {
                out.extend_from_slice(&bytes[index..span.prefix_end]);
                out.extend_from_slice(PLACEHOLDER.as_bytes());
                redactions.push(Redaction {
                    kind: span.kind,
                    bytes: span.value_len,
                });
                index = span.prefix_end + span.value_len;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }

    if redactions.is_empty() {
        return Masked {
            text: Cow::Borrowed(text),
            redactions,
        };
    }
    Masked {
        text: Cow::Owned(into_text(out)),
        redactions,
    }
}

struct SecretSpan {
    prefix_end: usize,
    value_len: usize,
    kind: SecretKind,
}

struct ValueSpan {
    prefix_end: usize,
    value_len: usize,
}

fn find_secret_span(text: &[u8], start: usize) -> Option<SecretSpan> {
    if start > 0 && text[start - 1].is_ascii_alphanumeric() {
        return None;
    }

    #[cfg(test)]
    tests::MATCHER_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));

    if let Some(span) = matches_basic_auth_url(text, start) {
        return Some(span);
    }
    if let Some(span) = matches_aws_access_key(text, start) {
        return Some(span);
    }
    if let Some(span) = matches_sensitive_assignment(text, start) {
        return Some(span);
    }
    for prefix in SECRET_PREFIXES {
        if (start == 0 || !is_assignment_key_char(text[start - 1]))
            && start + prefix.len() < text.len()
            && text[start..start + prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
            && let Some(value) = secret_assignment_value_span(text, start, start + prefix.len())
        {
            return Some(SecretSpan {
                prefix_end: value.prefix_end,
                value_len: value.value_len,
                kind: SecretKind::Assignment,
            });
        }
    }
    if start + 3 < text.len() {
        return matches_inline_key(text, start);
    }
    None
}

fn matches_inline_key(text: &[u8], start: usize) -> Option<SecretSpan> {
    if start > 0 && is_token_char(text[start - 1]) {
        return None;
    }
    for prefix in INLINE_PREFIXES {
        if start + prefix.len() < text.len() && text[start..].starts_with(prefix.as_bytes()) {
            let mut end = start + prefix.len();
            while end < text.len() && is_token_char(text[end]) {
                end += 1;
            }
            let total = end - start;
            if total >= 16 {
                return Some(SecretSpan {
                    prefix_end: start,
                    value_len: total,
                    kind: SecretKind::Token,
                });
            }
        }
    }
    matches_github_token(text, start)
}

fn matches_github_token(text: &[u8], start: usize) -> Option<SecretSpan> {
    if start + 40 > text.len() {
        return None;
    }
    if !GITHUB_PREFIXES.iter().any(|prefix| text[start..].starts_with(prefix)) {
        return None;
    }
    let mut end = start + 4;
    while end < text.len() && is_token_char(text[end]) {
        end += 1;
    }
    if end - (start + 4) < 36 {
        return None;
    }
    Some(SecretSpan {
        prefix_end: start,
        value_len: end - start,
        kind: SecretKind::GithubToken,
    })
}

fn matches_aws_access_key(text: &[u8], start: usize) -> Option<SecretSpan> {
    for prefix in AWS_PREFIXES {
        if start + 20 > text.len() || !text[start..].starts_with(prefix) {
            continue;
        }
        let candidate = &text[start..start + 20];
        if !candidate
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            return None;
        }
        if start > 0 && is_token_char(text[start - 1]) {
            return None;
        }
        if start + 20 < text.len() && is_token_char(text[start + 20]) {
            return None;
        }
        return Some(SecretSpan {
            prefix_end: start,
            value_len: 20,
            kind: SecretKind::AwsAccessKey,
        });
    }
    None
}

/// Credentials embedded in a URL's authority, for any scheme.
fn matches_basic_auth_url(text: &[u8], start: usize) -> Option<SecretSpan> {
    let credential_start = scheme_authority_start(text, start)?;
    let mut authority_end = credential_start;
    while authority_end < text.len() {
        let byte = text[authority_end];
        if is_whitespace(byte) {
            break;
        }
        if matches!(byte, b'/' | b'?' | b'#') {
            break;
        }
        authority_end += 1;
    }

    let authority = &text[credential_start..authority_end];
    let at = credential_start + authority.iter().rposition(|byte| *byte == b'@')?;
    let credentials = &text[credential_start..at];
    if credentials.is_empty() || !credentials.contains(&b':') {
        return None;
    }
    Some(SecretSpan {
        prefix_end: credential_start,
        value_len: at - credential_start,
        kind: SecretKind::UrlCredentials,
    })
}

/// The offset just past `scheme://`, when `start` begins a URL scheme.
///
/// Requires the byte before `start` not to be part of a scheme, so a scan that
/// steps one byte at a time cannot match `res://` inside `postgres://` and mask
/// from the wrong offset.
fn scheme_authority_start(text: &[u8], start: usize) -> Option<usize> {
    if start > 0 && is_scheme_char(text[start - 1]) {
        return None;
    }
    if !text.get(start)?.is_ascii_alphabetic() {
        return None;
    }
    let mut end = start + 1;
    while end < text.len() && is_scheme_char(text[end]) {
        end += 1;
    }
    text[end..].starts_with(b"://").then_some(end + 3)
}

const fn is_scheme_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.')
}

fn matches_sensitive_assignment(text: &[u8], start: usize) -> Option<SecretSpan> {
    if start > 0 && is_assignment_key_char(text[start - 1]) {
        return None;
    }
    if !is_assignment_key_char(text[start]) {
        return None;
    }

    let mut equals = start;
    while equals < text.len() && is_assignment_key_char(text[equals]) {
        equals += 1;
    }
    if equals == start || equals >= text.len() || text[equals] != b'=' {
        return None;
    }
    if !sensitive_assignment_key(&text[start..equals]) {
        return None;
    }

    let value = secret_assignment_value_span(text, start, equals + 1)?;
    Some(SecretSpan {
        prefix_end: value.prefix_end,
        value_len: value.value_len,
        kind: SecretKind::Assignment,
    })
}

fn secret_assignment_value_span(text: &[u8], assignment_start: usize, value_start: usize) -> Option<ValueSpan> {
    let value = assignment_value_span(text, assignment_start, value_start)?;
    if is_pure_symbolic_assignment(text, assignment_start, value_start, &value) {
        return None;
    }
    Some(value)
}

fn is_pure_symbolic_assignment(text: &[u8], assignment_start: usize, value_start: usize, value: &ValueSpan) -> bool {
    if text[value_start] == b'\'' {
        return false;
    }
    if !is_pure_shell_variable_reference(&text[value.prefix_end..value.prefix_end + value.value_len]) {
        return false;
    }
    let value_end = value.prefix_end + value.value_len;
    let outer_double_quoted = assignment_start > 0 && text[assignment_start - 1] == b'"';
    if text[value_start] != b'"' && !outer_double_quoted {
        return value_end == text.len() || is_shell_word_boundary(text, value_end);
    }

    let closing_quote = value_end;
    if closing_quote >= text.len() || text[closing_quote] != b'"' {
        return false;
    }
    let next = closing_quote + 1;
    next == text.len() || is_shell_word_boundary(text, next)
}

fn is_shell_word_boundary(text: &[u8], index: usize) -> bool {
    match text[index] {
        b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b')' => true,
        b'<' | b'>' => index + 1 == text.len() || text[index + 1] != b'(',
        _ => false,
    }
}

fn is_pure_shell_variable_reference(value: &[u8]) -> bool {
    if value.len() < 2 || value[0] != b'$' {
        return false;
    }
    if value[1] == b'{' {
        return value.len() >= 4
            && value[value.len() - 1] == b'}'
            && is_shell_variable_name(&value[2..value.len() - 1]);
    }
    is_shell_variable_name(&value[1..])
}

fn is_shell_variable_name(value: &[u8]) -> bool {
    let Some((&first, rest)) = value.split_first() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && rest.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
}

fn assignment_value_span(text: &[u8], assignment_start: usize, value_start: usize) -> Option<ValueSpan> {
    if value_start >= text.len() {
        return None;
    }

    let first = text[value_start];
    if first == b'"' || first == b'\'' {
        let content_start = value_start + 1;
        let mut end = content_start;
        while end < text.len() && !matches!(text[end], b'\n' | b'\r') && text[end] != first {
            end += 1;
        }
        let value_len = end - content_start;
        return (value_len >= 1).then_some(ValueSpan {
            prefix_end: content_start,
            value_len,
        });
    }

    if assignment_start > 0 && text[assignment_start - 1] == b'"' {
        let mut end = value_start;
        while end < text.len() && !matches!(text[end], b'\n' | b'\r' | b'"') {
            end += 1;
        }
        let value_len = end - value_start;
        return (value_len >= 1).then_some(ValueSpan {
            prefix_end: value_start,
            value_len,
        });
    }

    let mut end = value_start;
    while end < text.len() && !matches!(text[end], b'\n' | b'\r' | b'"' | b'\'') && !is_whitespace(text[end]) {
        end += 1;
    }
    (end != value_start).then_some(ValueSpan {
        prefix_end: value_start,
        value_len: end - value_start,
    })
}

fn sensitive_assignment_key(key: &[u8]) -> bool {
    const EXACT: [&str; 8] = [
        "password",
        "passwd",
        "api_key",
        "r-key01",
        "secret",
        "token",
        "private_key",
        "access_key",
    ];
    const SUBSTRINGS: [&str; 7] = [
        "password",
        "api_key",
        "r-key01",
        "secret",
        "token",
        "private_key",
        "access_key",
    ];
    EXACT.iter().any(|needle| key.eq_ignore_ascii_case(needle.as_bytes()))
        || SUBSTRINGS
            .iter()
            .any(|needle| contains_ignore_case_bytes(key, needle.as_bytes()))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    std::thread_local! {
        pub(super) static MATCHER_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
    }

    fn masked(text: &str) -> String {
        mask_secrets(text).into_string()
    }

    #[test]
    fn masking_an_ordinary_ascii_word_attempts_matchers_only_at_its_boundary() {
        let input = "ordinary".repeat(32 * 1024);
        MATCHER_ATTEMPTS.with(|attempts| attempts.set(0));
        let result = mask_secrets(&input);
        assert_eq!(result.as_str(), input);
        assert!(!result.is_modified());
        assert!(matches!(result.text, Cow::Borrowed(_)));
        MATCHER_ATTEMPTS.with(|attempts| assert_eq!(attempts.get(), 1));
    }

    #[test]
    fn non_alphanumeric_boundaries_keep_secret_precedence_and_exact_redaction_spans() {
        let input = concat!(
            "prefixPASSWORD=first ",
            "🙂sk-abcdefghijklmnop ",
            "_https://user:pw@host ",
            "-PASSWORD=last ",
            ".TOKEN=tail",
        );
        let result = mask_secrets(input);
        assert_eq!(
            result.as_str(),
            concat!(
                "prefixPASSWORD=[redacted] ",
                "🙂[redacted] ",
                "_https://[redacted]@host ",
                "-PASSWORD=[redacted] ",
                ".TOKEN=[redacted]",
            )
        );
        assert_eq!(
            result.redactions(),
            [
                Redaction {
                    kind: SecretKind::Assignment,
                    bytes: 5
                },
                Redaction {
                    kind: SecretKind::Token,
                    bytes: 19
                },
                Redaction {
                    kind: SecretKind::UrlCredentials,
                    bytes: 7
                },
                Redaction {
                    kind: SecretKind::Assignment,
                    bytes: 4
                },
                Redaction {
                    kind: SecretKind::Assignment,
                    bytes: 4
                },
            ]
        );
    }

    #[test]
    fn env_style_secrets_are_masked() {
        assert_eq!(
            masked("AI_GATEWAY_API_KEY=abcdefghijklmnop end"),
            "AI_GATEWAY_API_KEY=[redacted] end"
        );
    }

    #[test]
    fn quoted_sensitive_assignments_keep_their_quotes() {
        let input = "API_KEY=\"double-secret\"\nPASSWORD='single-secret'\nACCESS_TOKEN=\"access-secret\"";
        let out = masked(input);
        assert_eq!(
            out,
            "API_KEY=\"[redacted]\"\nPASSWORD='[redacted]'\nACCESS_TOKEN=\"[redacted]\""
        );
        for leaked in ["double-secret", "single-secret", "access-secret"] {
            assert!(!out.contains(leaked), "{leaked} survived");
        }
    }

    #[test]
    fn pure_symbolic_sensitive_assignments_are_preserved() {
        let input = concat!(
            "AI_GATEWAY_API_KEY=\"$key\"\n",
            "sandbox -e \"AI_GATEWAY_API_KEY=$key\" \"$@\"\n",
            "GITHUB_TOKEN=$token\n",
            "DATABASE_URL=\"${database_url}\"\n",
            "TOKEN=\"$token\"; run-next\n",
            "PASSWORD=\"$password\"\tcheck-next\n",
            "ACCESS_TOKEN=\"$token\">token.out\n",
            "SECRET_KEY=\"$key\")",
        );
        assert_eq!(masked(input), input);
    }

    #[test]
    fn compound_or_literal_sensitive_assignments_are_masked() {
        let input = concat!(
            "AI_GATEWAY_API_KEY=\"literal-value\"\n",
            "sandbox -e \"AI_GATEWAY_API_KEY=literal-value\"\n",
            "sandbox -e \"AI_GATEWAY_API_KEY=$key literal-suffix\"\n",
            "sandbox -e \"GITHUB_TOKEN=$token;literal-suffix\"\n",
            "sandbox -e \"ACCESS_TOKEN=$token>token.out\"\n",
            "sandbox -e \"SECRET_KEY=$key$tail\"\n",
            "sandbox -e \"GITHUB_TOKEN=$token-suffix\"\n",
            "sandbox -e \"API_KEY=$(load-key)\"\n",
            "GITHUB_TOKEN=\"$token-suffix\"\n",
            "DATABASE_URL=\"${database_url:-fallback}\"\n",
            "API_KEY=\"$(load-key)\"\n",
            "VERCEL_OIDC_TOKEN=\"$token\"literal-suffix\n",
            "OPENAI_API_KEY=$key\"literal-suffix\"\n",
            "PASSWORD=\"$password\"\x0bliteral-suffix\n",
            "ACCESS_TOKEN=\"$token\"\x0cliteral-suffix\n",
            "SECRET=\"$secret\"\rliteral-suffix\n",
            "AI_GATEWAY_API_KEY=\"$key\"(literal-suffix)\n",
            "GITHUB_TOKEN=\"$token\"<(literal-suffix)\n",
            "ACCESS_TOKEN=\"$token\">(literal-suffix)\n",
            "SECRET_KEY=\"$key",
        );
        assert_eq!(
            masked(input),
            concat!(
                "AI_GATEWAY_API_KEY=\"[redacted]\"\n",
                "sandbox -e \"AI_GATEWAY_API_KEY=[redacted]\"\n",
                "sandbox -e \"AI_GATEWAY_API_KEY=[redacted]\"\n",
                "sandbox -e \"GITHUB_TOKEN=[redacted]\"\n",
                "sandbox -e \"ACCESS_TOKEN=[redacted]\"\n",
                "sandbox -e \"SECRET_KEY=[redacted]\"\n",
                "sandbox -e \"GITHUB_TOKEN=[redacted]\"\n",
                "sandbox -e \"API_KEY=[redacted]\"\n",
                "GITHUB_TOKEN=\"[redacted]\"\n",
                "DATABASE_URL=\"[redacted]\"\n",
                "API_KEY=\"[redacted]\"\n",
                "VERCEL_OIDC_TOKEN=\"[redacted]\"literal-suffix\n",
                "OPENAI_API_KEY=[redacted]\"literal-suffix\"\n",
                "PASSWORD=\"[redacted]\"\x0bliteral-suffix\n",
                "ACCESS_TOKEN=\"[redacted]\"\x0cliteral-suffix\n",
                "SECRET=\"[redacted]\"\rliteral-suffix\n",
                "AI_GATEWAY_API_KEY=\"[redacted]\"(literal-suffix)\n",
                "GITHUB_TOKEN=\"[redacted]\"<(literal-suffix)\n",
                "ACCESS_TOKEN=\"[redacted]\">(literal-suffix)\n",
                "SECRET_KEY=\"[redacted]",
            )
        );
    }

    #[test]
    fn benign_quoted_assignments_are_left_alone() {
        let input = "PROJECT_NAME=\"secret-service\"\nGREETING='hello world'";
        let result = mask_secrets(input);
        assert_eq!(result.as_str(), input);
        assert!(!result.is_modified());
        assert!(matches!(result.text, Cow::Borrowed(_)));
    }

    #[test]
    fn inline_tokens_are_masked() {
        assert_eq!(masked("token sk-abcdefghijklmnop now"), "token [redacted] now");
    }

    #[test]
    fn an_inline_prefix_inside_an_ordinary_word_is_left_alone() {
        let input = "printf output > ask-turn-default-auto.txt";
        assert_eq!(masked(input), input);
    }

    #[test]
    fn the_expanded_pattern_set_is_covered() {
        let input = concat!(
            "aws=AKIA0123456789ABCDEF\n",
            "github=ghs_abcdefghijklmnopqrstuvwxyz0123456789AB\n",
            "url=https://user:token@example.com/path\n",
            "password=hunter2\n",
            "CUSTOM_API_KEY=abc123",
        );
        let out = masked(input);
        assert_eq!(
            out,
            concat!(
                "aws=[redacted]\n",
                "github=[redacted]\n",
                "url=https://[redacted]@example.com/path\n",
                "password=[redacted]\n",
                "CUSTOM_API_KEY=[redacted]",
            )
        );
        assert!(!out.contains("AKIA0123456789ABCDEF"));
    }

    #[test]
    fn every_redaction_is_reported_with_its_kind() {
        let result = mask_secrets("aws=AKIA0123456789ABCDEF and sk-abcdefghijklmnop");
        let kinds: Vec<SecretKind> = result.redactions().iter().map(|r| r.kind).collect();
        assert_eq!(kinds, vec![SecretKind::AwsAccessKey, SecretKind::Token]);
        assert_eq!(result.redactions()[0].bytes, 20);
    }

    #[test]
    fn credentials_are_masked_for_any_scheme() {
        assert_eq!(
            masked("http://user:pass@example.com/x"),
            "http://[redacted]@example.com/x"
        );
        assert_eq!(
            masked("postgres://admin:s3cret@db.internal:5432/app"),
            "postgres://[redacted]@db.internal:5432/app"
        );
    }

    #[test]
    fn a_password_containing_an_at_is_fully_masked() {
        let out = masked("https://user:p@ss@example.com/x");
        assert_eq!(out, "https://[redacted]@example.com/x");
        assert!(!out.contains("ss@example"));
    }

    #[test]
    fn a_host_without_credentials_is_left_alone() {
        assert_eq!(
            masked("postgres://db.internal:5432/app"),
            "postgres://db.internal:5432/app"
        );
        assert_eq!(masked("https://user@example.com/x"), "https://user@example.com/x");
    }

    #[test]
    fn a_scheme_suffix_does_not_shift_the_masked_span() {
        assert_eq!(masked("postgres://admin:pw@db/app"), "postgres://[redacted]@db/app");
    }

    #[test]
    fn masking_leaves_text_decodable() {
        let out = masked("\u{1f642} API_KEY=secret-value \u{4f60}\u{597d}");
        assert!(std::str::from_utf8(out.as_bytes()).is_ok());
        assert!(out.contains('\u{1f642}'));
        assert!(!out.contains("secret-value"));
    }
}
