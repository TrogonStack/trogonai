use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::{Context, Result};
use board_client::BoardClient;
use connectrpc::{ErrorCode, Protocol};
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

pub(super) struct Fixture {
    _broker: common::Server,
    pub(super) board: String,
    pub(super) owner: BoardClient,
    pub(super) observer: BoardClient,
    pub(super) machine: BoardClient,
    /// The same workload, writing as its `scout` profile.
    pub(super) scout: BoardClient,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    /// The owner reads and writes everywhere. The machine works in `dev` and the observer reads it.
    pub(super) async fn start() -> Result<Self> {
        let broker = common::Server::start().await;
        let auth = Arc::new(TestAuthority {
            owner: Ulid::generate().to_string(),
            observer: Ulid::generate().to_string(),
        });
        let gateway = Gateway {
            store: Store::open(broker.jetstream().await)
                .await?
                .with_supervision_writes(true),
            auth: auth.clone(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
        let connect = |token: &str| board_client::connect(&endpoint, Protocol::Connect, Some(token), None);
        let owner = connect(&auth.owner)?;
        let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
        owner
            .mutate_board(serde_json::from_value(
                json!({"boardId": board, "createName": "Agents"}),
            )?)
            .await?;
        let (read, post, label, manage) = (
            "PERMISSION_READ",
            "PERMISSION_POST",
            "PERMISSION_LABEL",
            "PERMISSION_MANAGE",
        );
        let all = [read, post, label, manage];
        let owner_grantee = json!({"person": "owner"});
        // The most specific pattern decides, so the grants on `dev` would hide the owner's on `*`.
        for (id, pattern, grantee, permissions) in [
            ("owner", "*", owner_grantee.clone(), all.to_vec()),
            ("owner-dev", "dev", owner_grantee, all.to_vec()),
            ("observer", "dev", json!({"person": "observer"}), vec![read]),
            ("machine", "dev", json!({"workload": "machine"}), vec![read, post]),
        ] {
            owner
                .mutate_board(serde_json::from_value(json!({"boardId": board, "grant": {
                    "id": id, "pattern": pattern, "grantee": grantee, "permissions": permissions,
                }}))?)
                .await?;
        }
        Ok(Self {
            _broker: broker,
            observer: connect(&auth.observer)?,
            machine: connect(&auth.machine_credential())?,
            scout: board_client::connect(
                &endpoint,
                Protocol::Connect,
                Some(&auth.machine_credential()),
                Some("scout"),
            )?,
            owner,
            board,
            server,
        })
    }

    pub(super) async fn change(
        &self,
        client: &BoardClient,
        task: Option<&str>,
        action: Value,
    ) -> Result<api::WriteResponse> {
        let mut request = action;
        request["boardId"] = json!(self.board);
        if let Some(task) = task {
            request["taskId"] = json!(task);
        }
        Ok(client.change_task(serde_json::from_value(request)?).await?.into_owned())
    }

    pub(super) async fn create(&self, channel: &str) -> Result<String> {
        let created = self
            .change(
                &self.owner,
                None,
                json!({"create": {"post": {"channel": channel, "content": {"markdown": "work"}}}}),
            )
            .await?;
        created.task_id.context("created task has no id")
    }

    pub(super) async fn claim(&self, client: &BoardClient, task: &str, lease_ms: u64) -> Result<u64> {
        let claimed = self
            .change(client, Some(task), json!({"claim": {"leaseMs": lease_ms.to_string()}}))
            .await?;
        Ok(claimed.lease.as_option().context("claim has no lease")?.epoch)
    }

    pub(super) async fn complete(&self, channel: &str) -> Result<String> {
        let task = self.create(channel).await?;
        let epoch = self.claim(&self.owner, &task, 60_000).await?;
        self.change(
            &self.owner,
            Some(&task),
            json!({"complete": {"epoch": epoch.to_string()}}),
        )
        .await?;
        Ok(task)
    }
}

impl Fixture {
    async fn post(&self, client: &BoardClient, channel: &str, text: &str, extra: Value) -> Result<String> {
        let mut create = json!({"post": {"channel": channel, "content": {"markdown": text}, "labels": {"kind": text}}});
        create
            .as_object_mut()
            .context("create is an object")?
            .extend(extra.as_object().cloned().unwrap_or_default());
        self.change(client, None, json!({"create": create}))
            .await?
            .task_id
            .context("created task has no id")
    }

    async fn list(&self, client: &BoardClient, query: Value) -> Result<api::ListTasksResponse> {
        let mut request = query;
        request["boardId"] = json!(self.board);
        Ok(client.list_tasks(serde_json::from_value(request)?).await?.into_owned())
    }

    /// The texts of the tasks a query returns, in order.
    async fn texts(&self, client: &BoardClient, query: Value) -> Result<Vec<String>> {
        let listed = self.list(client, query).await?;
        assert_eq!(listed.next, "", "everything fits in one page");
        Ok(listed.tasks.iter().map(text).collect())
    }
}

fn text(entry: &api::TaskListEntry) -> String {
    let root = entry.root.as_option().unwrap();
    root.content.as_option().unwrap().markdown.clone()
}

/// One task in every state, named after it, oldest first, then others that filters tell apart.
async fn every_state(fixture: &Fixture) -> Result<()> {
    let (owner, machine) = (&fixture.owner, &fixture.machine);
    let ready = fixture.post(owner, "dev", "ready", json!({})).await?;
    fixture.post(owner, "dev", "waiting", json!({"needs": [ready]})).await?;
    for (state, action) in [
        ("claimed", None),
        ("completed", Some(json!({"complete": {"epoch": "1"}}))),
        ("failed", Some(json!({"fail": {"epoch": "1", "reason": "broke"}}))),
        ("expired", None),
    ] {
        let task = fixture.post(owner, "dev", state, json!({})).await?;
        let lease = if state == "expired" { 1 } else { 60_000 };
        fixture.claim(machine, &task, lease).await?;
        if let Some(action) = action {
            fixture.change(machine, Some(&task), action).await?;
        }
    }
    for (state, action) in [
        ("blocked", json!({"block": {"reason": "needs a key"}})),
        ("canceled", json!({"cancel": {}})),
    ] {
        let task = fixture.post(owner, "dev", state, json!({})).await?;
        fixture.change(owner, Some(&task), action).await?;
    }
    fixture.post(machine, "dev", "machine", json!({})).await?;
    fixture
        .post(owner, "secret", "assigned", json!({"assignee": "machine"}))
        .await?;
    let deleted = fixture.post(owner, "dev", "deleted", json!({})).await?;
    owner
        .write_message(serde_json::from_value(json!({
            "boardId": fixture.board,
            "threadId": deleted.replacen("tsk_", "thr_", 1),
            "delete": {"messageId": deleted.replacen("tsk_", "thr_", 1)},
        }))?)
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    Ok(())
}

#[tokio::test]
async fn a_task_list_filters_by_state_channel_owner_assignee_and_label() -> Result<()> {
    let fixture = Fixture::start().await?;
    every_state(&fixture).await?;
    let owner = &fixture.owner;
    let open = [
        "ready", "waiting", "claimed", "expired", "blocked", "machine", "assigned",
    ];
    let all = [
        "ready",
        "waiting",
        "claimed",
        "completed",
        "failed",
        "expired",
        "blocked",
        "canceled",
        "machine",
        "assigned",
    ];
    for (query, expected) in [
        (json!({}), &open[..]),
        (json!({"state": "open"}), &open[..]),
        (json!({"state": "all"}), &all[..]),
        (json!({"state": "ready"}), &["ready", "expired", "machine", "assigned"]),
        (json!({"state": "waiting"}), &["waiting"]),
        (json!({"state": "claimed"}), &["claimed"]),
        (json!({"state": "blocked"}), &["blocked"]),
        (json!({"state": "completed"}), &["completed"]),
        (json!({"state": "failed"}), &["failed"]),
        (json!({"state": "canceled"}), &["canceled"]),
        (json!({"channel": "*"}), &open[..]),
        (json!({"channel": "secret"}), &["assigned"]),
        (json!({"owner": "machine"}), &["machine"]),
        (json!({"owner": "me", "state": "failed"}), &["failed"]),
        (json!({"assignee": "machine"}), &["assigned"]),
        (json!({"assignee": "me"}), &[]),
        (json!({"label": ["kind=ready|blocked"]}), &["ready", "blocked"]),
        (json!({"label": ["board.task=claimed"]}), &["claimed"]),
        (json!({"label": ["kind", "kind=waiting"]}), &["waiting"]),
    ] {
        assert_eq!(fixture.texts(owner, query.clone()).await?, expected, "{query}");
    }
    assert_eq!(
        fixture.texts(&fixture.observer, json!({"state": "all"})).await?,
        all[..9],
        "the observer cannot read `secret`"
    );
    for query in [json!({"state": "nope"}), json!({"limit": 501})] {
        let error = fixture.list(owner, query.clone()).await.unwrap_err();
        let error = error.downcast_ref::<connectrpc::ConnectError>().unwrap();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "{query}");
    }
    Ok(())
}

#[tokio::test]
async fn a_task_list_pages_in_creation_order_without_gaps_or_repeats() -> Result<()> {
    let fixture = Fixture::start().await?;
    every_state(&fixture).await?;
    let whole = fixture.list(&fixture.owner, json!({"state": "all"})).await?.tasks;
    for limit in 1..=whole.len() + 1 {
        let mut pages = Vec::new();
        let mut query = json!({"state": "all", "limit": limit});
        loop {
            let page = fixture.list(&fixture.owner, query.clone()).await?;
            let last = page.next.is_empty();
            assert!(page.tasks.len() == limit || last, "only the last page is short");
            assert!(!page.tasks.is_empty(), "a cursor always leads to more");
            pages.extend(page.tasks);
            if last {
                break;
            }
            query["after"] = json!(page.next);
        }
        assert_eq!(pages, whole, "limit {limit}");
    }
    Ok(())
}

#[tokio::test]
async fn a_listed_task_shows_a_lease_only_while_it_is_claimed() -> Result<()> {
    let fixture = Fixture::start().await?;
    every_state(&fixture).await?;
    for entry in fixture.list(&fixture.owner, json!({"state": "all"})).await?.tasks {
        let name = text(&entry);
        let task = entry.task.as_option().unwrap();
        let state = match name.as_str() {
            "expired" | "machine" | "assigned" => "ready",
            state => state,
        };
        assert_eq!(task.state, state, "{name}");
        assert_eq!(task.thread_id, entry.thread_id);
        assert_eq!(
            task.lease.as_option().map(|lease| (lease.holder.as_str(), lease.epoch)),
            (name == "claimed").then_some(("machine", 1)),
            "{name}"
        );
        assert_eq!(entry.owner, if name == "machine" { "machine" } else { "owner" });
        assert_eq!(entry.channel, if name == "assigned" { "secret" } else { "dev" });
        let root = entry.root.as_option().unwrap();
        assert_eq!(root.labels.get("kind"), Some(&name));
        assert_eq!(
            task.reason.as_deref(),
            match name.as_str() {
                "failed" => Some("broke"),
                "blocked" => Some("needs a key"),
                _ => None,
            }
        );
    }
    Ok(())
}
