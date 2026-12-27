use serde_json::json;
use ureq::Body;
use ureq::http::{Request, Response, header};

use super::*;

use self::constants::{BASE, HEAD};

mod constants;

struct FakeApi {
    status: u16,
    remaining: Option<u32>,
    body: Vec<u8>,
}

impl Transport for FakeApi {
    fn send(&self, request: Request<()>) -> Result<Response<Body>> {
        ensure!(request.method() == "GET");
        ensure!(
            request.uri().to_string() == format!("https://api.github.com/repos/example/demo/compare/{BASE}...{HEAD}")
        );
        ensure!(request.headers()[header::ACCEPT] == "application/vnd.github.diff");
        let mut response = Response::builder().status(self.status);
        if let Some(remaining) = self.remaining {
            response = response.header("x-ratelimit-remaining", remaining);
        }
        Ok(response.body(Body::builder().data(self.body.clone()))?)
    }
}

fn connector() -> Result<GitHub<FakeApi>> {
    Ok(GitHub {
        repository: repository_name("Example/Demo")?,
        repository_id: NonZeroU64::new(1).context("fixture repository")?,
        allow_fork_approval: false,
        transport: FakeApi {
            status: 200,
            remaining: None,
            body: b"diff --git a/x b/x\n".to_vec(),
        },
    })
}

fn delivery() -> Value {
    json!({
        "action": "opened",
        "number": 12,
        "repository": {"id": 1, "full_name": "Example/Demo"},
        "pull_request": {
            "head":{"sha":HEAD,"repo":{"id":1}},
            "base":{"sha":BASE,"repo":{"id":1}},
            "diff_url":"https://untrusted.invalid/user-selected",
        },
        "approval": {"revision":"untrusted"},
        "diff":"untrusted"
    })
}

fn decode(client: &GitHub<FakeApi>, payload: &Value) -> Result<Option<Event>> {
    client.decode("delivery", &HeaderMap::new(), &serde_json::to_vec(payload)?)
}

#[test]
fn resolves_only_the_pinned_compare_without_webhook_urls() -> Result<()> {
    let client = connector()?;
    let event = decode(&client, &delivery())?.context("expected a match")?;
    assert_eq!(event.id, "delivery");
    assert_eq!(event.source, SOURCE);
    assert!(event.approval.is_none());
    assert_eq!(client.resolve(&event, "diff")?, json!("diff --git a/x b/x\n"));
    assert!(client.resolve(&event, "diff_url").is_err());
    Ok(())
}

#[test]
fn compare_errors_report_status_without_exposing_response_content() -> Result<()> {
    let mut client = connector()?;
    let event = decode(&client, &delivery())?.context("expected a match")?;
    client.transport.body = b"private response".to_vec();
    for (status, remaining, reason) in [
        (401, None, "check token"),
        (403, Some(5), "check repository access and rate limits"),
        (403, Some(0), "rate limited, retry later"),
        (429, None, "rate limited, retry later"),
        (503, None, "server error, retry later"),
    ] {
        client.transport.status = status;
        client.transport.remaining = remaining;
        let error = client.resolve(&event, "diff").err().context("expected HTTP failure")?;
        assert_eq!(format!("{error:#}"), format!("GitHub compare HTTP {status} ({reason})"));
    }
    Ok(())
}

#[test]
fn redirects_bad_content_and_oversized_diffs_fail_closed() -> Result<()> {
    let mut client = connector()?;
    let event = decode(&client, &delivery())?.context("expected a match")?;
    client.transport.status = 302;
    let redirect = client
        .resolve(&event, "diff")
        .err()
        .context("expected unexpected status")?;
    assert!(!redirect.is::<trogon_workflows::activation::ContextRejected>());
    client.transport.status = 200;
    client.transport.body = b"{}".to_vec();
    assert!(client.resolve(&event, "diff").is_err());
    client.transport.body = b"diff --git a/x b/x\n".to_vec();
    client.transport.body.resize(1_048_577, b'X');
    let oversized = client
        .resolve(&event, "diff")
        .err()
        .context("expected oversized diff")?;
    assert!(oversized.is::<trogon_workflows::activation::ContextRejected>());
    Ok(())
}

#[test]
fn requires_matching_repository_and_an_unambiguous_event_header() -> Result<()> {
    let client = connector()?;
    let payload = serde_json::to_vec(&delivery())?;
    let mut headers = HeaderMap::new();
    headers.insert("Nats-Msg-Id", "delivery");
    assert!(client.decode("delivery", &headers, &payload).is_err());
    headers.insert("X-GitHub-Event", "pull_request");
    assert!(client.decode("delivery", &headers, &payload)?.is_some());
    headers.append("x-github-event", "issues");
    assert!(client.decode("delivery", &headers, &payload).is_err());
    assert!(client.decode("unknown", &HeaderMap::new(), &payload).is_err());
    for (path, replacement) in [
        ("/repository/id", json!(2)),
        ("/repository/full_name", json!("other/demo")),
    ] {
        let mut body = delivery();
        *body.pointer_mut(path).context("bad fixture")? = replacement;
        assert!(decode(&client, &body)?.is_none());
    }
    Ok(())
}

#[test]
fn forks_are_denied_or_require_approval_of_the_exact_revision() -> Result<()> {
    let mut client = connector()?;
    let mut payload = delivery();
    payload["pull_request"]["head"]["repo"] = json!({"id":2,"fork":false});
    assert!(decode(&client, &payload)?.is_none());
    let before = client.identity();
    client.allow_fork_approval = true;
    assert_ne!(before, client.identity());
    let approval = decode(&client, &payload)?
        .and_then(|event| event.approval)
        .context("missing approval")?;
    assert_eq!(approval.revision, HEAD);
    assert_eq!(approval.subject, "https://github.com/example/demo/pull/12");
    Ok(())
}

#[test]
fn skips_deleted_head_repositories_even_when_forks_are_allowed() -> Result<()> {
    let mut client = connector()?;
    let mut payload = delivery();
    payload["pull_request"]["head"]["repo"] = Value::Null;
    assert!(decode(&client, &payload)?.is_none());
    client.allow_fork_approval = true;
    assert!(decode(&client, &payload)?.is_none());
    payload["pull_request"]["head"] = json!({"sha": HEAD});
    assert!(decode(&client, &payload).is_err());
    Ok(())
}

#[test]
fn rejects_malformed_or_missing_identifiers() -> Result<()> {
    for name in ["a/..", "user/repo/extra", "foo/bar?x", "foo%2f/bar", "a/", "/b"] {
        assert!(repository_name(name).is_err());
    }
    let client = connector()?;
    for field in ["id", "full_name"] {
        let mut body = delivery();
        body["repository"].as_object_mut().context("bad fixture")?.remove(field);
        assert!(decode(&client, &body).is_err());
    }
    for (path, replacement) in [
        ("/pull_request/base/repo/id", json!(2)),
        ("/pull_request/base/sha", json!("main")),
        ("/pull_request/head/sha", json!("a".repeat(41))),
        ("/pull_request/head/repo/id", Value::Null),
        ("/number", json!(0)),
    ] {
        let mut body = delivery();
        *body.pointer_mut(path).context("bad fixture")? = replacement;
        assert!(decode(&client, &body).is_err());
    }
    Ok(())
}

#[test]
fn cli_requires_a_pinned_repository_and_opts_out_of_forks_by_default() -> Result<()> {
    let args = [
        "trogon-github-workflows",
        "--repository",
        "Example/Demo",
        "--repository-id",
        "42",
        "--token-file",
        "credentials",
        "validate",
        "review.workflow.yaml",
    ];
    let options = Options::try_parse_from(args)?;
    assert_eq!(options.repository, "example/demo");
    assert_eq!(options.repository_id.get(), 42);
    assert!(!options.allow_fork_approval);
    let mut invalid = args;
    invalid[4] = "0";
    assert!(Options::try_parse_from(invalid).is_err());
    Ok(())
}
