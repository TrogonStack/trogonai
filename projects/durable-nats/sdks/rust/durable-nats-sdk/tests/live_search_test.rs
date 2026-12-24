//! Search and batch replay over Connect-RPC against a real `durable-nats`
//! server and NATS.
//!
//! Requires Docker and the pre-built `durable-nats` binary.
//! Run with:
//!   cargo test --test live_search_test -- --include-ignored

use std::sync::Arc;

use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient, SearchOptions};
use durable_nats_sdk::replay::{replay_pending, PendingOptions};
use durable_nats_sdk::worker::Registry;
mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

fn ids(page: &durable_nats_sdk::promises::SearchPage) -> Vec<&str> {
    page.promises.iter().map(|p| p.id.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn search_and_replay_pending_over_connect_rpc() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    let network = Arc::new(ConnectNetwork::new(nats_url, "live-search", http_url));
    let transport = Arc::new(Transport::new(network, "live-search"));
    let promises = PromiseClient::new(transport.clone());

    for (id, fn_name, tenant) in [
        ("run-0", "wf", "x"),
        ("run-1", "wf", "y"),
        ("run-2", "wf", "x"),
        ("run-3", "wf", "y"),
        ("run-4", "wf", "x"),
        ("quiet-0", "quiet", "x"),
    ] {
        promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:fn", fn_name)
                    .tag("tenant", tenant),
            )
            .await
            .expect("create root");
    }
    promises
        .create(
            CreateOptions::new("run-0/0", i64::MAX)
                .tag("workflow:fn", "wf")
                .tag("workflow:branch", "run-0")
                .tag("tenant", "x"),
        )
        .await
        .expect("create child");
    promises
        .resolve("run-4", codec::encode(&"done").unwrap())
        .await
        .expect("resolve run-4");

    let by_state = promises
        .search(SearchOptions {
            state: Some("pending".to_owned()),
            tags: [("workflow:fn".to_owned(), "wf".to_owned())].into(),
            ..Default::default()
        })
        .await
        .expect("search by state");
    assert_eq!(
        ids(&by_state),
        ["run-0", "run-0/0", "run-1", "run-2", "run-3"]
    );
    assert!(by_state.cursor.is_none());

    let resolved = promises
        .search(SearchOptions {
            state: Some("resolved".to_owned()),
            ..Default::default()
        })
        .await
        .expect("search resolved");
    assert_eq!(ids(&resolved), ["run-4"]);

    let by_tag = promises
        .search(SearchOptions {
            state: Some("pending".to_owned()),
            tags: [
                ("workflow:fn".to_owned(), "wf".to_owned()),
                ("tenant".to_owned(), "y".to_owned()),
            ]
            .into(),
            ..Default::default()
        })
        .await
        .expect("search by tag");
    assert_eq!(ids(&by_tag), ["run-1", "run-3"]);

    let mut seen = Vec::new();
    let mut cursor = None;
    let mut pages = 0;
    loop {
        let page = promises
            .search(SearchOptions {
                state: Some("pending".to_owned()),
                tags: [("workflow:fn".to_owned(), "wf".to_owned())].into(),
                limit: Some(2),
                cursor: cursor.take(),
                inventory_token: None,
            })
            .await
            .expect("search page");
        assert!(page.promises.len() <= 2);
        seen.extend(page.promises.iter().map(|p| p.id.clone()));
        pages += 1;
        match page.cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, ["run-0", "run-0/0", "run-1", "run-2", "run-3"]);
    assert_eq!(pages, 3);

    let mut registry = Registry::new();
    registry.register("wf", |_ctx, _args| async move {
        Ok(codec::encode(&"done").unwrap())
    });
    registry.register("quiet", |_ctx, _args| async move {
        Ok(codec::encode(&"done").unwrap())
    });
    let ignoring_child = replay_pending(
        transport.clone(),
        &registry,
        "wf",
        PendingOptions {
            page_size: Some(2),
            limit: None,
        },
    )
    .await
    .expect("replay_pending");
    let root_ids: Vec<&str> = ignoring_child
        .runs
        .iter()
        .map(|r| r.root_id.as_str())
        .collect();
    assert_eq!(root_ids, ["run-0", "run-1", "run-2", "run-3"]);
    assert_eq!(ignoring_child.counts.diverged, 1);
    assert_eq!(ignoring_child.counts.completed, 3);
    assert!(!ignoring_child.safe_to_deploy());

    let quiet = replay_pending(
        transport.clone(),
        &registry,
        "quiet",
        PendingOptions::default(),
    )
    .await
    .expect("replay_pending quiet");
    assert_eq!(quiet.counts.completed, 1);
    assert!(quiet.safe_to_deploy());

    let mut effectful = Registry::new();
    effectful.register("a", |_ctx, _args| async move {
        Ok(codec::encode(&"a").unwrap())
    });
    effectful.register("wf", |ctx, _args| async move {
        ctx.step("a", vec![]).await?;
        Ok(codec::encode(&"done").unwrap())
    });
    let unsafe_report = replay_pending(
        transport.clone(),
        &effectful,
        "wf",
        PendingOptions::default(),
    )
    .await
    .expect("replay_pending with new effect");
    assert_eq!(unsafe_report.counts.new_effect, 3);
    assert_eq!(unsafe_report.counts.diverged, 1);
    assert!(!unsafe_report.safe_to_deploy());
    live.close().await.expect("live harness cleanup");
}
