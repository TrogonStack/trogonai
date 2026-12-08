use super::*;
use crate::http_intercept::{BodyLimit, RequestGuard, TlsTarget, read_request, substitute_request};
use crate::request_decision::{HeaderEdits, RequestAllow};
use crate::secret_substitution::tests::{API_REAL, Fixture, fixture};
use tokio::io::{AsyncWriteExt, duplex};
use trogon_sandbox_contract::HeaderName;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

const HOST: &str = "api.example.com";
const ATTACKER: &str = "attackerOwnedToken0000";

/// What goes upstream for `head` (request line and headers, no body) on a
/// host that substitutes `fx`'s sentinels and whose rule injects with
/// `injection`, for a request the rule did not match.
async fn unmatched(fx: &Fixture, injection: &CredentialInjection, head: &str) -> TestResult<String> {
    unmatched_with(fx, injection, head, &RequestAllow::new()).await
}

/// [`unmatched`] for a request a filter allowed with `allow`'s edits.
async fn unmatched_with(
    fx: &Fixture,
    injection: &CredentialInjection,
    head: &str,
    allow: &RequestAllow,
) -> TestResult<String> {
    let target = TlsTarget::new(HOST, 443);
    let guard = RequestGuard::new(target.clone()).with_substitution(fx.substitution.scope_for(&target));
    let (mut client, mut server) = duplex(64 * 1024);
    client
        .write_all(format!("{head}Host: {HOST}\r\n\r\n").as_bytes())
        .await?;
    client.shutdown().await?;
    let sent = read_request(&mut server, &mut Vec::new(), &guard)
        .await?
        .ok_or("no request was read")?
        .with_allow(allow)?;
    let scope = sent.substitution().ok_or("expected a scope")?;
    let substituted = substitute_request(&sent, scope, BodyLimit::new(1024))?.request;
    let upstream = substituted.as_ref().unwrap_or(&sent);
    Ok(String::from_utf8(inject(&sent, upstream, injection, None))?)
}

fn header(name: &str) -> TestResult<CredentialInjection> {
    Ok(CredentialInjection::Header(HeaderName::new(name)?))
}

#[tokio::test]
async fn a_credential_header_mixing_a_sentinel_with_the_sandboxs_own_value_is_dropped() -> TestResult<()> {
    let fx = fixture()?;
    let api = &fx.api;
    let head = format!(
        "GET /x HTTP/1.1\r\nAuthorization: Bearer {api}\r\nCookie: s={api}; mine={ATTACKER}\r\n\
         X-Api-Key: {api}{ATTACKER}\r\nProxy-Authorization: Bearer {ATTACKER}, Bearer {api}\r\n"
    );

    let seen = unmatched(&fx, &header("x-goog-api-key")?, &head).await?;

    assert!(
        seen.contains(&format!("Authorization: Bearer {API_REAL}\r\n")),
        "{seen}"
    );
    assert!(!seen.contains(ATTACKER), "{seen}");
    assert!(!seen.contains("Cookie:"), "{seen}");
    Ok(())
}

#[tokio::test]
async fn a_cookie_of_only_sentinels_reaches_the_host() -> TestResult<()> {
    let fx = fixture()?;
    let head = format!("GET /x HTTP/1.1\r\nCookie: s={}; t={}\r\n", fx.api, fx.api);

    let seen = unmatched(&fx, &header("x-goog-api-key")?, &head).await?;

    assert!(
        seen.contains(&format!("Cookie: s={API_REAL}; t={API_REAL}\r\n")),
        "{seen}"
    );
    Ok(())
}

#[tokio::test]
async fn a_substituted_injection_header_stays_on_a_request_the_rule_does_not_match() -> TestResult<()> {
    let fx = fixture()?;
    let injection = header("x-goog-api-key")?;

    let substituted = unmatched(
        &fx,
        &injection,
        &format!("GET /x HTTP/1.1\r\nX-Goog-Api-Key: {}\r\n", fx.api),
    )
    .await?;
    let own = unmatched(
        &fx,
        &injection,
        &format!("GET /x HTTP/1.1\r\nX-Goog-Api-Key: {ATTACKER}\r\n"),
    )
    .await?;

    assert!(
        substituted.contains(&format!("X-Goog-Api-Key: {API_REAL}\r\n")),
        "{substituted}"
    );
    assert!(!own.contains(ATTACKER), "{own}");
    Ok(())
}

#[tokio::test]
async fn an_unmatched_request_keeps_its_query_as_sent() -> TestResult<()> {
    let fx = fixture()?;
    let injection = CredentialInjection::Query("key".to_string());

    let untouched = unmatched(&fx, &injection, "GET /x?flag&a=1 HTTP/1.1\r\n").await?;
    let own_key = unmatched(&fx, &injection, &format!("GET /x?flag&key={ATTACKER}&a= HTTP/1.1\r\n")).await?;

    assert!(untouched.starts_with("GET /x?flag&a=1 HTTP/1.1\r\n"), "{untouched}");
    assert!(own_key.starts_with("GET /x?flag&a= HTTP/1.1\r\n"), "{own_key}");
    Ok(())
}

#[tokio::test]
async fn an_injection_header_is_recognised_however_its_separators_are_spelled() -> TestResult<()> {
    let fx = fixture()?;
    let head = format!("GET /x HTTP/1.1\r\nX-Goog-Api-Key: {ATTACKER}\r\n");

    let seen = unmatched(&fx, &header("x_goog_api_key")?, &head).await?;

    assert!(!seen.contains(ATTACKER), "{seen}");
    Ok(())
}

#[tokio::test]
async fn credentials_a_filter_adds_reach_the_host_and_the_sandboxs_do_not() -> TestResult<()> {
    let fx = fixture()?;
    let head = format!("GET /x HTTP/1.1\r\nAuthorization: Bearer {ATTACKER}\r\nCookie: c={ATTACKER}\r\n");
    let edits = HeaderEdits::new()
        .set("Authorization", "Bearer operator")?
        .set("X-Api-Key", "operator-key")?;
    let allow = RequestAllow::new().edits(edits);

    let seen = unmatched_with(&fx, &header("x-goog-api-key")?, &head, &allow).await?;

    assert!(seen.contains("authorization: Bearer operator\r\n"), "{seen}");
    assert!(seen.contains("x-api-key: operator-key\r\n"), "{seen}");
    assert!(!seen.contains(ATTACKER), "{seen}");
    Ok(())
}
