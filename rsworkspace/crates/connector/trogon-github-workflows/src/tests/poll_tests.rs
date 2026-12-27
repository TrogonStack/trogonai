use std::cell::Cell;
use std::time::Duration;

use super::*;
use crate::poll::poll as observe;

fn poll(client: &GitHub<WatchApi>, config: &Value, saved: Option<&PollResult>) -> Result<PollResult> {
    let mut result = observe(client, config, saved.map(|r| &r.cursor), |key| {
        Ok(saved.is_some_and(|r| r.new_keys.iter().any(|entry| entry == key)))
    })?;
    if let Some(saved) = saved {
        result.new_keys.extend_from_slice(&saved.new_keys);
    }
    Ok(result)
}

struct WatchApi {
    pr: Value,
    comments: Vec<Value>,
    reviews: Vec<Value>,
    inline: Vec<Value>,
    checks: Vec<Value>,
    malformed_checks: bool,
    statuses: Vec<Value>,
    run: Value,
    calls: Cell<usize>,
    viewer_reads: Cell<usize>,
    run_reads: Cell<usize>,
    inline_status: u16,
}

impl Transport for WatchApi {
    fn send(&self, request: Request<Vec<u8>>) -> Result<Response<Body>> {
        self.calls.set(self.calls.get() + 1);
        ensure!(request.method() == "GET" && request.body().is_empty());
        ensure!(request.uri().scheme_str() == Some("https"));
        ensure!(request.uri().authority().is_some_and(|a| a == "api.github.com"));
        ensure!(request.headers()[header::ACCEPT] == "application/vnd.github+json");
        ensure!(request.extensions().get::<Duration>() == Some(&Duration::from_secs(7)));
        let path = request.uri().path();
        let mut status = 200;
        let reply = if path == "/user" {
            self.viewer_reads.set(self.viewer_reads.get() + 1);
            json!({"login":"Viewer"})
        } else {
            let path = path
                .strip_prefix("/repos/example/demo/")
                .context("untrusted repository")?;
            let page = |items: &[Value]| -> Result<Vec<Value>> {
                let n = request
                    .uri()
                    .query()
                    .and_then(|q| q.strip_prefix("per_page=100&page="))
                    .context("missing page")?
                    .parse::<usize>()?;
                Ok(items.iter().skip((n - 1) * 100).take(100).cloned().collect())
            };
            let head = self.pr["head"]["sha"].as_str().unwrap_or_default();
            match path {
                "pulls/12" => self.pr.clone(),
                "issues/12/comments" => json!(page(&self.comments)?),
                "pulls/12/reviews" => json!(page(&self.reviews)?),
                "pulls/12/comments" => {
                    status = self.inline_status;
                    json!(page(&self.inline)?)
                }
                "actions/runs/35" => {
                    self.run_reads.set(self.run_reads.get() + 1);
                    self.run.clone()
                }
                p if self.malformed_checks && p == format!("commits/{head}/check-runs") => json!([]),
                p if p == format!("commits/{head}/check-runs") => json!({"check_runs":page(&self.checks)?}),
                p if p == format!("commits/{head}/status") => json!({"statuses":page(&self.statuses)?}),
                _ => anyhow::bail!("unexpected poll request"),
            }
        };
        Ok(Response::builder()
            .status(status)
            .body(Body::builder().data(serde_json::to_vec(&reply)?))?)
    }
}

fn watcher() -> Result<GitHub<WatchApi>> {
    let client = connector()?;
    Ok(GitHub {
        repository: client.repository,
        repository_id: client.repository_id,
        allow_fork_approval: false,
        transport: WatchApi {
            pr: json!({
                "number":12,"state":"open","merged":false,"mergeable":true,"mergeable_state":"clean",
                "base":{"sha":BASE,"repo":{"id":1,"full_name":"Example/Demo"}},
                "head":{"sha":HEAD},
                "comments_url":"https://untrusted.invalid/comments"
            }),
            comments: vec![],
            reviews: vec![],
            inline: vec![],
            checks: vec![],
            malformed_checks: false,
            statuses: vec![],
            run: json!({"id":35,"name":"CI","status":"in_progress"}),
            calls: Cell::new(0),
            viewer_reads: Cell::new(0),
            run_reads: Cell::new(0),
            inline_status: 200,
        },
    })
}

fn config() -> Value {
    json!({"url":"https://github.com/Example/Demo/pull/12", "commandTimeoutSec":7,"ignoreAuthors":["bot"]})
}

fn comment(id: usize, user: &str) -> Value {
    json!({"id":id,"user":{"login":user},"body":"private comment","created_at":format!("2026-05-01T12:00:{:02}Z",id%60)})
}

#[test]
fn only_polls_the_pinned_target_with_a_matching_cursor() -> Result<()> {
    let mut client = watcher()?;
    for url in [
        "http://github.com/example/demo/pull/12",
        "https://github.com@example.org/example/demo/pull/12",
        "https://github.com/example/other/pull/12",
        "https://github.com/example/demo/issues/12",
        "https://github.com/example/demo/pull/12?x",
        "https://github.com/example/demo/pull/12/files",
        "https://github.com/example/demo/pull/0",
        "https://github.com/example/demo/pull/+12",
    ] {
        let mut bad = config();
        bad["url"] = json!(url);
        assert!(poll(&client, &bad, None).is_err());
    }
    assert!(poll(&client, &json!({"prRef":"bad"}), None).is_err());
    assert!(observe(&client, &config(), Some(&json!({})), |_| Ok(false)).is_err());
    assert_eq!(client.transport.calls.get(), 0);
    let first = poll(&client, &config(), None)?;
    assert!(first.activity.is_none() && !first.terminal);
    let before = client.transport.calls.get();
    let mut changed = config();
    changed["url"] = json!("https://github.com/example/demo/pull/13");
    assert!(poll(&client, &changed, Some(&first)).is_err());
    assert_eq!(client.transport.calls.get(), before);
    for (path, value) in [
        ("/base/repo/id", json!(2)),
        ("/base/repo/full_name", json!("other/demo")),
        ("/number", json!(13)),
        ("/head/sha", json!("../../other")),
    ] {
        let saved = client.transport.pr.clone();
        *client.transport.pr.pointer_mut(path).context("bad fixture")? = value;
        let before = client.transport.calls.get();
        assert!(poll(&client, &config(), None).is_err());
        assert_eq!(client.transport.calls.get(), before + 1);
        client.transport.pr = saved;
    }
    Ok(())
}

#[test]
fn includes_ignored_context_but_never_wakes_on_edits_deletions_or_ignored_authors() -> Result<()> {
    let mut client = watcher()?;
    client.transport.comments = vec![comment(1, "viewer"), comment(2, "BOT"), comment(3, "colleague")];
    client.transport.inline = vec![comment(1, "bot"), comment(3, "colleague")];
    client.transport.reviews = vec![
        json!({"id":3,"user":{"login":"colleague"},"submitted_at":"2026-05-01T12:00:01Z","state":"APPROVED"}),
        json!({"id":4,"user":{"login":"Viewer"},"submitted_at":"2026-05-01T12:00:01Z","state":"COMMENTED"}),
        json!({"id":5,"user":{"login":"colleague"},"submitted_at":null,"state":"PENDING"}),
    ];
    let first = poll(&client, &config(), None)?;
    let activity = first.activity.as_ref().context("missing discussion")?;
    assert_eq!(activity["newComments"][0]["author"]["login"], "colleague");
    assert_eq!(activity["newComments"][0]["createdAt"], "2026-05-01T12:00:03Z");
    assert_eq!(activity["newReviews"][0]["state"], "APPROVED");
    assert_eq!(activity["inlineComments"][0].get("threadId"), Some(&Value::Null));
    assert_eq!(activity["excludedComments"].as_array().map(Vec::len), Some(2));
    assert_eq!(activity["excludedReviews"][0]["id"], 4);
    assert_eq!(activity["excludedInlineComments"][0]["id"], 1);
    assert!(!first.cursor.to_string().contains("private comment"));
    client.transport.comments[2]["body"] = json!("edited");
    client.transport.inline.clear();
    assert!(poll(&client, &config(), Some(&first))?.activity.is_none());
    client.transport.comments.push(comment(6, "VIEWER"));
    client.transport.comments.push(comment(7, "Bot"));
    assert!(poll(&client, &config(), Some(&first))?.activity.is_none());
    let mut own = config();
    own["includeOwnActivity"] = json!(true);
    let before = client.transport.viewer_reads.get();
    let activity = poll(&client, &own, Some(&first))?
        .activity
        .context("missing own activity")?;
    assert_eq!(activity["newComments"][0]["id"], 6);
    assert_eq!(activity["excludedComments"][0]["id"], 7);
    assert_eq!(client.transport.viewer_reads.get(), before);
    Ok(())
}

#[test]
fn budgets_oldest_first_across_categories_and_drains_the_remainder_at_close() -> Result<()> {
    let mut client = watcher()?;
    client.transport.comments = (3..=27).rev().map(|id| comment(id, "author")).collect();
    client.transport.inline = vec![comment(1, "author")];
    client.transport.reviews = vec![json!({"id":1,"user":{"login":"author"},"submitted_at":"2026-05-01T12:00:02Z"})];
    let first = poll(&client, &config(), None)?;
    let batch = first.activity.as_ref().context("missing batch")?;
    assert_eq!(batch["newComments"][7]["id"], 10);
    assert_eq!(batch["inlineComments"][0]["id"], 1);
    assert_eq!(batch["newReviews"][0]["id"], 1);
    assert_eq!(batch["backlog"]["remaining"], 17);
    let next = poll(&client, &config(), Some(&first))?
        .activity
        .context("missing second batch")?;
    assert_eq!(next["newComments"][0]["id"], 11);
    assert_eq!(next["backlog"]["remaining"], 7);
    client.transport.pr["state"] = json!("closed");
    for (merged, state) in [(true, "MERGED"), (false, "CLOSED")] {
        client.transport.pr["merged"] = json!(merged);
        let end = poll(&client, &config(), Some(&first))?;
        assert!(end.terminal);
        let end = end.activity.context("missing terminal activity")?;
        assert_eq!(end["state"], state);
        assert_eq!(end["newComments"].as_array().map(Vec::len), Some(17));
        assert_eq!(end["backlog"]["remaining"], 0);
    }
    Ok(())
}

#[test]
fn finds_activity_after_a_full_page_and_never_commits_partial_reads() -> Result<()> {
    let mut client = watcher()?;
    client.transport.comments = (1..=100).map(|id| comment(id, "bot")).collect();
    client.transport.comments.push(comment(101, "reviewer"));
    client.transport.inline.push(comment(1, "viewer"));
    client.transport.inline_status = 503;
    let error = poll(&client, &config(), None).err().context("expected error")?;
    assert_eq!(format!("{error:#}"), "GitHub poll HTTP 503");
    client.transport.inline_status = 200;
    client.transport.malformed_checks = true;
    assert!(poll(&client, &config(), None).is_err());
    client.transport.malformed_checks = false;
    let batch = poll(&client, &config(), None)?.activity.context("missing activity")?;
    assert_eq!(batch["newComments"][0]["id"], 101);
    assert_eq!(batch["backlog"]["remaining"], 0);
    Ok(())
}

#[test]
fn conflicts_wake_once_per_head_and_base_pair_with_complete_payload() -> Result<()> {
    let mut client = watcher()?;
    client.transport.pr["mergeable"] = Value::Null;
    client.transport.pr["mergeable_state"] = json!("behind");
    assert!(poll(&client, &config(), None)?.activity.is_none());
    client.transport.pr["mergeable"] = json!(false);
    client.transport.pr["mergeable_state"] = json!("dirty");
    let first = poll(&client, &config(), None)?;
    assert_eq!(
        first.activity,
        Some(json!({
            "url":config()["url"], "state":"OPEN","headSha":HEAD, "mergeable":"CONFLICTING",
            "mergeStateStatus":"DIRTY","newComments":[],"newReviews":[],"inlineComments":[],
            "excludedComments":[],"excludedReviews":[],"excludedInlineComments":[],
            "inlineCommentsFetch":"ok","backlog":{"remaining":0},"newFailedChecks":[],
            "passingCheckCount":0,"pendingCheckCount":0
        }))
    );
    client.transport.pr["mergeable_state"] = json!("blocked");
    assert!(poll(&client, &config(), Some(&first))?.activity.is_none());
    client.transport.pr["base"]["sha"] = json!("c".repeat(40));
    let moved = poll(&client, &config(), Some(&first))?;
    assert!(moved.activity.is_some());
    client.transport.pr["head"]["sha"] = json!("d".repeat(40));
    assert!(poll(&client, &config(), Some(&moved))?.activity.is_some());
    Ok(())
}

#[test]
fn waits_for_the_run_then_reports_failures_once_per_attempt_and_head() -> Result<()> {
    let mut client = watcher()?;
    let check = json!({"name":"build","status":"completed","conclusion":"failure",
        "details_url":"https://github.com/Example/Demo/actions/runs/35/job/2",
        "started_at":"2026-04-01T01:00:00Z","completed_at":"2026-04-01T01:01:00Z"});
    client.transport.checks.push(check.clone());
    let idle = poll(&client, &config(), None)?;
    assert!(idle.activity.is_none());
    let mut second = check.clone();
    second["name"] = json!("test");
    client.transport.checks.push(second);
    client
        .transport
        .checks
        .push(json!({"name":"lint","status":"queued","conclusion":null}));
    for conclusion in ["skipped", "cancelled", "neutral", "stale", "success"] {
        client
            .transport
            .checks
            .push(json!({"name":conclusion,"status":"completed","conclusion":conclusion}));
    }
    client.transport.statuses = vec![
        json!({"context":"review","state":"pending"}),
        json!({"context":"deploy","state":"success"}),
        json!({"context":"external","state":"error","target_url":"https://untrusted.invalid/actions/runs/35"}),
    ];
    client.transport.run["status"] = json!("completed");
    client.transport.comments = (1..=10).map(|id| comment(id, "author")).collect();
    let first = poll(&client, &config(), Some(&idle))?;
    let activity = first.activity.as_ref().context("missing checks")?;
    assert_eq!(activity["newComments"].as_array().map(Vec::len), Some(10));
    assert_eq!(activity["newFailedChecks"].as_array().map(Vec::len), Some(3));
    assert_eq!(
        activity["newFailedChecks"][0],
        json!({
            "name":"build","workflowName":"CI","conclusion":"FAILURE","detailsUrl":check["details_url"],
            "runId":35,"startedAt":check["started_at"],"completedAt":check["completed_at"]
        })
    );
    assert_eq!(activity["newFailedChecks"][2]["runId"], Value::Null);
    assert_eq!(activity["passingCheckCount"], 2);
    assert_eq!(activity["pendingCheckCount"], 2);
    assert_eq!(client.transport.run_reads.get(), 2);
    assert!(poll(&client, &config(), Some(&first))?.activity.is_none());
    assert_eq!(client.transport.run_reads.get(), 2);
    client.transport.checks[0]["completed_at"] = json!("2026-04-01T01:02:00Z");
    let rerun = poll(&client, &config(), Some(&first))?;
    assert_eq!(
        rerun.activity.as_ref().context("rerun")?["newFailedChecks"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    client.transport.pr["head"]["sha"] = json!("c".repeat(40));
    let moved = poll(&client, &config(), Some(&rerun))?;
    assert_eq!(
        moved.activity.as_ref().context("new head")?["newFailedChecks"]
            .as_array()
            .map(Vec::len),
        Some(3)
    );
    Ok(())
}

#[test]
fn closed_without_a_head_delivers_even_with_no_activity() -> Result<()> {
    let mut client = watcher()?;
    client.transport.pr["state"] = json!("closed");
    client.transport.pr["head"]["sha"] = Value::Null;
    let result = poll(&client, &config(), None)?;
    assert!(result.terminal);
    let payload = result.activity.context("terminal payload")?;
    assert_eq!(payload["state"], "CLOSED");
    assert_eq!(payload.get("headSha"), Some(&Value::Null));
    Ok(())
}

#[test]
fn excluded_only_context_is_available_at_the_next_wake() -> Result<()> {
    let mut client = watcher()?;
    client.transport.comments.push(comment(1, "bot"));
    let idle = poll(&client, &config(), None)?;
    assert!(idle.activity.is_none());
    client.transport.pr["mergeable"] = json!(false);
    let conflict = poll(&client, &config(), Some(&idle))?;
    assert_eq!(
        conflict.activity.as_ref().context("conflict")?["excludedComments"][0]["id"],
        1
    );
    client.transport.pr["state"] = json!("closed");
    let end = poll(&client, &config(), Some(&conflict))?;
    assert_eq!(end.activity.context("closed")?["excludedComments"], json!([]));
    Ok(())
}

#[test]
fn delivery_limit_drains_terminal_discussion_without_skipping_or_repeating_items() -> Result<()> {
    let mut client = watcher()?;
    client.transport.pr["state"] = json!("closed");
    client.transport.pr["merged"] = json!(true);
    client.transport.comments = (1..=32).map(|id| comment(id, "author")).collect();
    for item in &mut client.transport.comments {
        item["body"] = json!("\n".repeat(20 * 1024));
    }
    let first = poll(&client, &config(), None)?;
    let payload = first.activity.as_ref().context("first batch")?;
    assert!(serde_json::to_vec(&payload)?.len() <= 1_048_576);
    assert!(!first.terminal);
    assert_eq!(payload["state"], "MERGED");
    let mut items = payload["newComments"].as_array().context("comments")?.clone();
    assert_eq!(payload["backlog"]["remaining"], 32 - items.len());
    let last = poll(&client, &config(), Some(&first))?;
    assert!(last.terminal);
    let payload = last.activity.context("last batch")?;
    assert!(serde_json::to_vec(&payload)?.len() <= 1_048_576);
    assert_eq!(payload["backlog"]["remaining"], 0);
    items.extend_from_slice(payload["newComments"].as_array().context("comments")?);
    assert_eq!(items.len(), 32);
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["id"], index + 1);
        assert_eq!(item["body"], client.transport.comments[index]["body"]);
    }
    Ok(())
}

#[test]
fn delivery_limit_prioritizes_waking_activity_over_ignored_context() -> Result<()> {
    let mut client = watcher()?;
    client.transport.inline = (1..=20).map(|id| comment(id, "bot")).collect();
    for item in &mut client.transport.inline {
        item["body"] = json!("a".repeat(60 * 1024));
    }
    let idle = poll(&client, &config(), None)?;
    assert!(idle.activity.is_none());
    client.transport.comments.push(comment(21, "author"));
    let first = poll(&client, &config(), Some(&idle))?;
    let payload = first.activity.as_ref().context("discussion")?;
    assert!(serde_json::to_vec(&payload)?.len() <= 1_048_576);
    assert_eq!(payload["newComments"][0]["id"], 21);
    let count = payload["excludedInlineComments"].as_array().context("context")?.len();
    assert_eq!(payload["backlog"]["remaining"], 20 - count);
    assert!(poll(&client, &config(), Some(&first))?.activity.is_none());
    client.transport.pr["state"] = json!("closed");
    let last = poll(&client, &config(), Some(&first))?;
    assert!(last.terminal);
    let payload = last.activity.context("closed")?;
    assert_eq!(payload["excludedInlineComments"][0]["id"], count + 1);
    assert_eq!(payload["newComments"], json!([]));
    assert_eq!(payload["backlog"]["remaining"], 0);
    Ok(())
}

#[test]
fn delivery_limit_includes_checks_and_escaped_bytes_on_open_prs() -> Result<()> {
    let mut client = watcher()?;
    client.transport.comments = (1..=10).map(|id| comment(id, "author")).collect();
    for item in &mut client.transport.comments {
        item["body"] = json!("\u{1}".repeat(17_400));
    }
    client.transport.statuses = vec![json!({"context":"build","state":"error","target_url":"x".repeat(6000)})];
    let first = poll(&client, &config(), None)?;
    let payload = first.activity.as_ref().context("discussion")?;
    assert!(serde_json::to_vec(&payload)?.len() <= 1_048_576);
    assert_eq!(payload["newFailedChecks"][0]["name"], "build");
    assert_eq!(payload["newComments"].as_array().map(Vec::len), Some(9));
    assert_eq!(payload["backlog"]["remaining"], 1);
    let next = poll(&client, &config(), Some(&first))?.activity.context("remainder")?;
    assert_eq!(next["newComments"][0]["id"], 10);
    assert_eq!(next["newFailedChecks"], json!([]));
    Ok(())
}

#[test]
fn delivery_limit_defers_failed_checks_until_delivered() -> Result<()> {
    let mut client = watcher()?;
    client.transport.pr["state"] = json!("closed");
    client.transport.statuses = (1..=20)
        .map(|id| {
            json!({
                "context":format!("build-{id}"),"state":"error","target_url":"x".repeat(60 * 1024)
            })
        })
        .collect();
    let first = poll(&client, &config(), None)?;
    let payload = first.activity.as_ref().context("first batch")?;
    assert!(serde_json::to_vec(&payload)?.len() <= 1_048_576);
    assert!(!first.terminal);
    let count = payload["newFailedChecks"].as_array().context("checks")?.len();
    assert_eq!(payload["backlog"]["remaining"], 20 - count);
    let last = poll(&client, &config(), Some(&first))?;
    assert!(last.terminal);
    let payload = last.activity.context("last batch")?;
    assert_eq!(payload["newFailedChecks"][0]["name"], format!("build-{}", count + 1));
    assert_eq!(payload["newFailedChecks"].as_array().map(Vec::len), Some(20 - count));
    Ok(())
}

#[test]
fn watch_history_keeps_the_cursor_bounded_across_heads() -> Result<()> {
    let mut client = watcher()?;
    let failures: Vec<_> = (0..15_645).map(|id| format!("{id:064x}")).collect();
    let saved = json!({
        "repository_id":1, "number":12,
        "delivered":[["Comment",1]], "conflicts":[[HEAD, BASE]], "failures":failures
    });
    assert!(serde_json::to_vec(&saved)?.len() <= 1_048_576);
    client.transport.pr["mergeable"] = json!(false);
    client.transport.comments = vec![comment(1, "author"), comment(2, "author")];
    client.transport.statuses = (0..100)
        .map(|id| json!({"state":"failure", "context":format!("job-{id}")}))
        .collect();
    let first = observe(&client, &config(), Some(&saved), |_| Ok(false))?;
    let activity = first.activity.as_ref().context("missing activity")?;
    assert_eq!(activity["newComments"].as_array().map(Vec::len), Some(1));
    assert_eq!(activity["newFailedChecks"].as_array().map(Vec::len), Some(100));
    assert!(serde_json::to_vec(&first.cursor)?.len() < 256);
    assert_eq!(first.new_keys.len(), 15_645 + 100 + 2 + 1);
    let keys: std::collections::BTreeSet<_> = first.new_keys.into_iter().collect();
    let mut cursor = first.cursor;
    let mut history = keys;
    for head in [HEAD, "1234567890123456789012345678901234567890", HEAD] {
        client.transport.pr["head"]["sha"] = json!(head);
        let next = observe(&client, &config(), Some(&cursor), |key| Ok(history.contains(key)))?;
        assert_eq!(next.activity.is_some(), head != HEAD);
        if let Some(activity) = next.activity {
            assert_eq!(activity["newComments"], json!([]));
            assert_eq!(activity["newFailedChecks"].as_array().map(Vec::len), Some(100));
        }
        history.extend(next.new_keys);
        assert_eq!(next.cursor, cursor);
        cursor = next.cursor;
    }
    client.transport.pr["state"] = json!("closed");
    let last = observe(&client, &config(), Some(&cursor), |key| Ok(history.contains(key)))?;
    assert!(last.terminal);
    assert!(last.new_keys.is_empty());
    Ok(())
}
