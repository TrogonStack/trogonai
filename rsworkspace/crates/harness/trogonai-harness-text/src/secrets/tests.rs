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
