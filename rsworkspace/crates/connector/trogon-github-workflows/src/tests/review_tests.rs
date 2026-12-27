use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use trogon_workflows::journal::{Journal, QueueDecision, Start};
use trogon_workflows::runtime::Runner;
use trogon_workflows::{recipe, runtime};

use super::constants::DRAFT;
use super::*;
use crate::ReviewDecision::{Approve, Publish, Reject};
use crate::ReviewStatus::{Approved, Published, Publishing, Rejected};
use crate::review::decide;

struct ReviewApi {
    current: Value,
    receipt: Value,
    reads: AtomicUsize,
    posts: AtomicUsize,
}

impl Transport for ReviewApi {
    fn send(&self, request: Request<Vec<u8>>) -> Result<Response<Body>> {
        let url = "https://api.github.com/repos/example/demo/pulls/12";
        let response = if request.method() == "GET" {
            self.reads.fetch_add(1, Ordering::SeqCst);
            ensure!(request.uri() == url);
            &self.current
        } else {
            self.posts.fetch_add(1, Ordering::SeqCst);
            ensure!(request.method() == "POST" && request.uri().to_string() == format!("{url}/reviews"));
            ensure!(request.headers()[header::CONTENT_TYPE] == "application/json");
            let body: Value = serde_json::from_slice(request.body())?;
            ensure!(body == json!({"commit_id":HEAD, "body":DRAFT, "event":"COMMENT"}));
            &self.receipt
        };
        Ok(Response::builder().body(Body::builder().data(serde_json::to_vec(response)?))?)
    }
}

fn publisher() -> Result<GitHub<ReviewApi>> {
    let client = connector()?;
    let mut current = delivery()["pull_request"].clone();
    current["number"] = json!(12);
    current["draft"] = json!(false);
    current["state"] = json!("open");
    Ok(GitHub {
        repository: client.repository,
        repository_id: client.repository_id,
        allow_fork_approval: false,
        transport: ReviewApi {
            current,
            receipt: json!({"id":123, "commit_id":HEAD, "state":"COMMENTED", "body":DRAFT}),
            reads: AtomicUsize::new(0),
            posts: AtomicUsize::new(0),
        },
    })
}

fn review<'a>(event: &'a Event, digest: &'a str) -> Review<'a> {
    Review {
        run_id: "run",
        event,
        head_sha: HEAD,
        draft: DRAFT,
        draft_sha256: digest,
    }
}

#[test]
fn rejection_is_terminal_and_approval_alone_never_contacts_github() -> Result<()> {
    let client = publisher()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("review.sqlite");
    let event = decode(&connector()?, &delivery())?.context("missing delivery")?;
    let digest = draft_sha256(DRAFT);
    let review = review(&event, &digest);
    assert!(decide(&client, &path, review, Publish).is_err());
    for first in [Reject, Approve] {
        let path = dir.path().join(format!("{first:?}.sqlite"));
        decide(&client, &path, review, first)?;
        for _ in 0..2 {
            assert_eq!(decide(&client, &path, review, Reject)?, Rejected);
        }
        for forbidden in [Approve, Publish] {
            assert!(decide(&client, &path, review, forbidden).is_err());
        }
    }
    assert_eq!(client.transport.reads.load(Ordering::SeqCst), 0);
    assert_eq!(client.transport.posts.load(Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn confirmations_and_stored_bindings_cannot_be_reused_for_other_targets() -> Result<()> {
    let client = publisher()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("review.sqlite");
    let event = decode(&connector()?, &delivery())?.context("missing delivery")?;
    let digest = draft_sha256(DRAFT);
    let review = review(&event, &digest);
    for invalid in [
        Review {
            head_sha: BASE,
            ..review
        },
        Review {
            draft: DRAFT.trim(),
            ..review
        },
        Review {
            draft: " ",
            draft_sha256: &draft_sha256(" "),
            ..review
        },
        Review {
            draft_sha256: "",
            ..review
        },
    ] {
        assert!(decide(&client, &path, invalid, Approve).is_err());
    }
    assert_eq!(decide(&client, &path, review, Approve)?, Approved);
    for (pointer, replacement) in [
        ("/number", json!(13)),
        ("/repository/id", json!(10)),
        ("/pull_request/head/sha", json!(BASE)),
        ("/pull_request/head/repo/id", json!(2)),
    ] {
        let mut changed = event.clone();
        *changed.payload.pointer_mut(pointer).context("fixture pointer")? = replacement;
        let head_sha = changed.payload["pull_request"]["head"]["sha"]
            .as_str()
            .context("fixture head")?;
        assert!(
            decide(
                &client,
                &path,
                Review {
                    event: &changed,
                    head_sha,
                    ..review
                },
                Publish
            )
            .is_err()
        );
    }
    let changed = Review {
        draft: DRAFT.trim(),
        draft_sha256: &draft_sha256(DRAFT.trim()),
        ..review
    };
    assert!(decide(&client, &path, changed, Publish).is_err());
    assert_eq!(client.transport.reads.load(Ordering::SeqCst), 0);
    assert_eq!(client.transport.posts.load(Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn requires_the_same_open_pull_request_before_sending_any_draft() -> Result<()> {
    let mut client = publisher()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("review.sqlite");
    let event = decode(&connector()?, &delivery())?.context("missing delivery")?;
    let digest = draft_sha256(DRAFT);
    let review = review(&event, &digest);
    decide(&client, &path, review, Approve)?;
    let current = client.transport.current.clone();
    for (pointer, replacement) in [
        ("/number", json!(9)),
        ("/state", json!("closed")),
        ("/draft", json!(true)),
        ("/base/repo/id", json!(2)),
        ("/head/repo", Value::Null),
        ("/head/sha", json!(BASE)),
    ] {
        client.transport.current = current.clone();
        *client
            .transport
            .current
            .pointer_mut(pointer)
            .context("fixture pointer")? = replacement;
        assert!(decide(&client, &path, review, Publish).is_err());
    }
    assert_eq!(client.transport.posts.load(Ordering::SeqCst), 0);
    client.transport.current = current;
    assert_eq!(decide(&client, &path, review, Publish)?, Published { review_id: 123 });
    Ok(())
}

#[test]
fn ambiguous_post_survives_restart_without_resending_or_disclosing_the_response() -> Result<()> {
    let mut client = publisher()?;
    client.transport.receipt["body"] = json!("private response");
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("review.sqlite");
    let event = decode(&connector()?, &delivery())?.context("missing delivery")?;
    let digest = draft_sha256(DRAFT);
    let review = review(&event, &digest);
    decide(&client, &path, review, Approve)?;
    let error = decide(&client, &path, review, Publish)
        .err()
        .context("expected bad receipt")?;
    assert!(!format!("{error:#}").contains("private response"));
    assert_eq!(client.transport.posts.load(Ordering::SeqCst), 1);
    let restarted = publisher()?;
    assert_eq!(decide(&restarted, &path, review, Publish)?, Publishing);
    assert!(decide(&restarted, &path, review, Reject).is_err());
    assert_eq!(restarted.transport.reads.load(Ordering::SeqCst), 0);
    assert_eq!(restarted.transport.posts.load(Ordering::SeqCst), 0);
    Ok(())
}

struct FixtureAgent(AtomicUsize);

impl Runner for FixtureAgent {
    fn run(&self, request: &runtime::Request) -> Result<String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        ensure!(request.agent == "reviewer");
        if request.key.ends_with("/findings") {
            ensure!(request.prompt.contains("Title: Test change") && request.prompt.contains("diff --git a/x b/x"));
            Ok("Check x:1".into())
        } else {
            ensure!(request.key == "/draft" && request.prompt.contains("Check x:1"));
            Ok(DRAFT.into())
        }
    }
}

fn run_recipe(path: &Path, event: &Event, agent: &FixtureAgent) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let recipe_path = dir.path().join("review.workflow.yaml");
    std::fs::write(&recipe_path, include_str!("../../recipes/review.workflow.yaml"))?;
    std::fs::write(
        dir.path().join("findings.workflow.json"),
        include_str!("../../recipes/findings.workflow.json"),
    )?;
    let recipe = recipe::load(&recipe_path)?;
    let journal = Journal::open(path)?;
    ensure!(matches!(
        journal.queue_if_needed(&recipe, event, "fixture")?,
        QueueDecision::Dispatch
    ));
    let outcome = journal
        .start(
            &recipe,
            Start::Delivery {
                event,
                approved_revision: None,
            },
            "fixture",
            agent,
            &connector()?,
        )?
        .context("expected completed run")?;
    Ok(outcome.run_id)
}

#[test]
fn gateway_delivery_to_private_recipe_and_concurrent_publication_replay() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("reviews.sqlite");
    let mut payload = delivery();
    payload["pull_request"]["title"] = json!("Test change");
    payload["pull_request"]["draft"] = json!(false);
    let mut headers = HeaderMap::new();
    headers.insert("X-GitHub-Event", "pull_request");
    headers.insert("Nats-Msg-Id", "fixture");
    headers.insert("X-GitHub-Delivery", "fixture");
    let event = connector()?
        .decode("fixture", &headers, &serde_json::to_vec(&payload)?)?
        .context("expected event")?;
    let agent = FixtureAgent(AtomicUsize::new(0));
    let run_id = run_recipe(&path, &event, &agent)?;
    assert_eq!(run_recipe(&path, &event, &agent)?, run_id);
    assert_eq!(agent.0.load(Ordering::SeqCst), 2);
    let journal = Journal::open(&path)?;
    let saved_event = journal.completed_event(&run_id)?;
    assert_eq!(saved_event, event);
    let draft = journal.output(&run_id)?.context("missing draft")?;
    assert_eq!(draft, DRAFT);
    let client = publisher()?;
    let review = Review {
        run_id: &run_id,
        event: &saved_event,
        draft: &draft,
        head_sha: HEAD,
        draft_sha256: &draft_sha256(&draft),
    };
    assert_eq!(decide(&client, &path, review, Approve)?, Approved);
    assert_eq!(client.transport.posts.load(Ordering::SeqCst), 0);
    std::thread::scope(|scope| -> Result<()> {
        let publish = || decide(&client, &path, review, Publish);
        let worker = scope.spawn(publish);
        publish()?;
        worker.join().map_err(|_| anyhow::anyhow!("worker failed"))??;
        Ok(())
    })?;
    assert_eq!(decide(&client, &path, review, Publish)?, Published { review_id: 123 });
    assert_eq!(client.transport.posts.load(Ordering::SeqCst), 1);
    Ok(())
}
