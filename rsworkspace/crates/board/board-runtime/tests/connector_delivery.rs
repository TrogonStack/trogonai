#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use anyhow::Context;
use buffa::Message as _;
use std::collections::BTreeSet;

use board_domain::{
    board::{
        AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorSyncGrant, Grant, Grantee, Permission,
        Principal,
    },
    thread::{ActorProfile, ConnectorActor, ConnectorActorKind, ConnectorOrigin, Content, ThreadAction},
};
use board_runtime::{
    Store,
    access::Caller,
    connector_delivery::{
        ConnectorAttachmentOutcome, ConnectorCopyInput, ConnectorDeliveryError, ConnectorFilesInput,
        ConnectorReceiptInput, ConnectorSyncCause, ConnectorTargetKind,
    },
    connector_import::ConnectorPostInput,
    pull_watchers::{InboxAck, InboxDisposition, InboxLease, InboxPushInput, SyncRegistration},
    test_support::Server,
};
use trogonai_proto::board::requests;
use ulid::Ulid;

const BOARD: &str = "brd-01jd0000000000000000000000";
const KEY: &str = "delivery";

fn caller(principal: Principal) -> Caller {
    Caller {
        can_create_board: matches!(principal, Principal::Person(_)),
        credential_until: None,
        profile: None,
        profile_details: None,
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            delegated_cap: None,
            role_cap: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
        },
    }
}

struct Fixture {
    broker: Server,
    store: Store,
    manager: Caller,
    connector: Caller,
    channel: ChannelPath,
}

impl Fixture {
    async fn start() -> anyhow::Result<Self> {
        let broker = Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let manager = caller(Principal::Person("manager".to_owned().try_into()?));
        let connector = caller(Principal::Workload("connector".to_owned().try_into()?));
        let channel: ChannelPath = "support/delivery".parse()?;
        for action in [
            BoardAction::Create {
                name: "Generic delivery ledger".into(),
            },
            BoardAction::CreateChannel { path: channel.clone() },
            BoardAction::Grant(Grant {
                id: "manager".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(manager.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            }),
            BoardAction::Grant(Grant {
                id: "connector".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(connector.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post]),
            }),
            BoardAction::SetConnectorSync(ConnectorSyncGrant {
                channel: channel.clone(),
                workload_id: "connector".to_owned().try_into()?,
                key: KEY.into(),
                enabled: true,
            }),
        ] {
            store.mutate_board(BOARD, &manager, action).await?;
        }
        store
            .pull_watchers()
            .await?
            .register_with_sync(
                BOARD,
                &connector.access,
                Default::default(),
                0,
                None,
                vec![SyncRegistration {
                    key: KEY.into(),
                    platform: "fixture".into(),
                }],
            )
            .await?;
        Ok(Self {
            broker,
            store,
            manager,
            connector,
            channel,
        })
    }

    async fn imported(&self) -> anyhow::Result<String> {
        self.imported_at("delivery:room:root", None, "delivery-root").await
    }

    async fn imported_at(&self, thread: &str, subthread: Option<&str>, id: &str) -> anyhow::Result<String> {
        let imported = self
            .store
            .import_connector_root(
                BOARD,
                &self.connector,
                ConnectorPostInput {
                    channel: &self.channel,
                    key: KEY,
                    from: Some(KEY),
                    id: Some(id),
                    author: "delivery:user:alice",
                    display: ConnectorActor {
                        handle: "alice".into(),
                        kind: ConnectorActorKind::Person.into(),
                        profile: ActorProfile {
                            name: "Alice".into(),
                            avatar: None,
                            workflow_repository: None,
                            workflow_repository_id: None,
                        }
                        .into(),
                    },
                    content: Content {
                        markdown: "external root".into(),
                        ..Default::default()
                    },
                    labels: Default::default(),
                    no_sync: false,
                    origin: Some(ConnectorOrigin {
                        channel: Some("delivery:room".into()),
                        thread: thread.into(),
                        message: "external/root".into(),
                        subthread: subthread.map(str::to_owned),
                        context: None,
                    }),
                    mentioned: Default::default(),
                    attachments: vec![],
                    links: vec![],
                    reply_to: None,
                    after: None,
                },
            )
            .await?;
        Ok(imported.thread_id)
    }

    async fn native(&self) -> anyhow::Result<String> {
        let id = format!("thr-{}", Ulid::new().to_string().to_ascii_lowercase());
        self.store
            .write_message(
                BOARD,
                &self.manager,
                &id,
                None,
                ThreadAction::Post {
                    channel: self.channel.as_str().into(),
                    content: Content {
                        markdown: "native root".into(),
                        ..Default::default()
                    },
                    labels: Default::default(),
                },
            )
            .await?;
        Ok(id)
    }

    async fn attach(
        &self,
        root: &str,
        target: &str,
        kind: ConnectorTargetKind,
    ) -> anyhow::Result<ConnectorAttachmentOutcome> {
        Ok(self
            .store
            .record_connector_receipt(
                BOARD,
                &self.connector,
                ConnectorReceiptInput::Thread {
                    message: root.into(),
                    target: target.into(),
                    target_kind: kind,
                    cause: ConnectorSyncCause::Config,
                },
            )
            .await?
            .attached
            .expect("thread receipt reports whether it attached"))
    }
}

struct JournalRefusal {
    js: async_nats::jetstream::Context,
    original: Option<async_nats::jetstream::stream::Config>,
}

impl JournalRefusal {
    async fn start(fixture: &Fixture) -> anyhow::Result<Self> {
        Self::admitting(fixture, 0).await
    }
    /// Refuses journal appends after `admitted` more events, such as the request binding a keyed
    /// reply records before its thread append.
    async fn admitting(fixture: &Fixture, admitted: u64) -> anyhow::Result<Self> {
        let js = fixture.broker.jetstream().await;
        let stream = js.get_stream("BOARD_EVENTS").await?;
        let info = stream.get_info().await?;
        let mut restricted = info.config.clone();
        restricted.max_messages = (info.state.messages + admitted).try_into()?;
        restricted.discard = async_nats::jetstream::stream::DiscardPolicy::New;
        let guard = Self {
            js,
            original: Some(info.config),
        };
        guard.js.update_stream(restricted).await?;
        Ok(guard)
    }
    async fn restore(&mut self) -> anyhow::Result<()> {
        if let Some(original) = self.original.as_ref() {
            self.js.update_stream(original.clone()).await?;
            self.original = None;
        }
        Ok(())
    }
}

impl Drop for JournalRefusal {
    fn drop(&mut self) {
        if let Some(original) = self.original.take() {
            let js = self.js.clone();
            tokio::spawn(async move {
                let _ = js.update_stream(original).await;
            });
        }
    }
}

impl Fixture {
    async fn external_reply(&self, root: &str) -> anyhow::Result<board_runtime::access::WriteReceipt> {
        self.external_reply_as(root, &self.connector).await
    }
    async fn external_reply_as(
        &self,
        root: &str,
        connector: &Caller,
    ) -> anyhow::Result<board_runtime::access::WriteReceipt> {
        Box::pin(
            self.store
                .import_connector_reply(BOARD, connector, root, self.reply_input()?),
        )
        .await
    }
    fn reply_input(&self) -> anyhow::Result<ConnectorPostInput<'_>> {
        Ok(ConnectorPostInput {
            channel: &self.channel,
            key: KEY,
            from: Some(KEY),
            id: Some("recover-reply"),
            author: "delivery:user:alice",
            display: ConnectorActor {
                handle: "alice".into(),
                kind: ConnectorActorKind::Person.into(),
                profile: ActorProfile {
                    name: "Alice".into(),
                    avatar: None,
                    workflow_repository: None,
                    workflow_repository_id: None,
                }
                .into(),
            },
            content: Content {
                markdown: "recoverable external reply".into(),
                ..Default::default()
            },
            labels: Default::default(),
            no_sync: false,
            origin: Some(ConnectorOrigin {
                channel: Some("delivery:room".into()),
                thread: "delivery:room:root".into(),
                message: "external/pending".into(),
                subthread: None,
                context: None,
            }),
            mentioned: Default::default(),
            attachments: vec![],
            links: vec![],
            reply_to: None,
            after: None,
        })
    }
    async fn external_reply_scoped(
        &self,
        root: &str,
        intake: &board_runtime::connector_admission::ConnectorIntake,
    ) -> anyhow::Result<board_runtime::access::WriteReceipt> {
        Box::pin(
            self.store
                .import_admitted_connector_reply(BOARD, &self.connector, intake, root, self.reply_input()?),
        )
        .await
    }
    async fn lease_reply_event(&self, count: usize) -> anyhow::Result<board_runtime::pull_watchers::InboxMatch> {
        let now: u64 = chrono::Utc::now().timestamp_millis().try_into()?;
        let queue = self.store.pull_watchers().await?;
        let events=(0..count).map(|i|InboxPushInput { platform_id:format!("pending-event-{i}"),channel:"delivery:room".into(),thread:"delivery:room:root".into(),event:serde_json::json!({"kind":"message","channel":"delivery:room","thread":"delivery:room:root","message":"external/pending","subthread":null,"context":null,"isRoot":false,"text":"recoverable external reply","author":{"id":"delivery:user:alice","handle":"alice","name":"Alice","avatar":null,"isBot":false}}),raw_json:None }).collect();
        queue
            .push_inbox(BOARD, &self.connector.access.principal, KEY, events, now)
            .await?;
        queue
            .pull_inbox(BOARD, &self.connector.access.principal, KEY, 1, now)
            .await?
            .into_iter()
            .next()
            .context("leased pending reply")
    }
    async fn intake(
        &self,
        leased: &board_runtime::pull_watchers::InboxMatch,
    ) -> anyhow::Result<board_runtime::connector_admission::ConnectorIntake> {
        Box::pin(self.store.admit_connector_intake(
            BOARD,
            &self.connector,
            KEY,
            InboxLease {
                id: &leased.event.id,
                lease: &leased.lease,
            },
        ))
        .await
    }
    /// Plants the write-ahead claim an older release left behind for a reply that was never acknowledged.
    async fn plant_pending(
        &self,
        root: &str,
        command: serde_json::Value,
        intake: serde_json::Value,
    ) -> anyhow::Result<(String, serde_json::Value, async_nats::jetstream::kv::Store)> {
        let js = self.broker.jetstream().await;
        let expected = js
            .get_stream("BOARD_EVENTS")
            .await?
            .get_last_raw_message_by_subject(&format!("trogonai.board.v1.events.{BOARD}.thread.{root}"))
            .await?
            .sequence;
        let id = command["action"]["id"].as_str().context("legacy reply id")?;
        let key = format!(
            "{BOARD}.{}",
            base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, id)
        );
        let pending = serde_json::json!({"Pending": {"expected": expected, "command": command, "intake": intake}});
        let claims = js.get_key_value("board-message-claims").await?;
        claims.create(&key, serde_json::to_vec(&pending)?.into()).await?;
        Ok((key, pending, claims))
    }
    async fn bound_reply_id(&self) -> anyhow::Result<String> {
        let stream = self.broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
        let last = stream.get_info().await?.state.last_sequence;
        for sequence in 1..=last {
            let Ok(message) = stream.get_raw_message(sequence).await else {
                continue;
            };
            if !message.subject.starts_with("trogonai.board.v1.events.tenant.requests.") {
                continue;
            }
            // Each event payload is the oneof case message; its type travels in the headers.
            let binding = requests::v1::RequestBound::decode_from_slice(&message.payload)?;
            if let Some(reply) = binding.reply {
                return Ok(reply);
            }
        }
        anyhow::bail!("the refused import bound no reply id")
    }
    async fn legacy_connector_pending(
        &self,
        root: &str,
        intake: serde_json::Value,
    ) -> anyhow::Result<(String, serde_json::Value, async_nats::jetstream::kv::Store)> {
        let command = serde_json::json!({
            "can_write_locked": false,
            "actor_is_workload": true,
            "actor_profile": {"name": "Alice"},
            "thread_id": root,
            "actor": "connector+delivery:user:alice",
            "idempotency_key": "board.connector.import:recover-reply",
            "action": {
                "op": "import_connector_reply",
                "id": self.bound_reply_id().await?,
                "content": {"markdown": "recoverable external reply"},
                "labels": {},
                "metadata": {
                    "key": {"value": "delivery"},
                    "from": {"value": "delivery"},
                    "origin": {"channel": "delivery:room", "thread": "delivery:room:root", "message": "external/pending"},
                    "author": {"handle": "alice", "profile": {"name": "Alice"}, "kind": "CONNECTOR_ACTOR_KIND_PERSON"},
                    "mentioned": {}
                },
                "no_sync": false,
                "after": null,
                "reply_to": null
            }
        });
        self.plant_pending(root, command, intake).await
    }
}

#[tokio::test]
async fn duplicate_import_is_settled_by_the_thread_stream_alone() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.imported().await?;
    let js = fixture.broker.jetstream().await;
    let subject = format!("trogonai.board.v1.events.{BOARD}.thread.{root}");
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let before = stream.get_last_raw_message_by_subject(&subject).await?.sequence;
    let again = fixture.imported().await;
    assert!(again.is_ok_and(|id| id == root));
    assert_eq!(
        stream.get_last_raw_message_by_subject(&subject).await?.sequence,
        before,
        "a duplicate import must not append"
    );
    Ok(())
}

#[tokio::test]
async fn pending_connector_reply_requires_current_authority_and_recovers_with_its_original_caller() -> anyhow::Result<()>
{
    let fixture = Fixture::start().await?;
    let root = fixture.imported().await?;
    let before = fixture.store.read_thread(BOARD, &fixture.manager, &root).await?;
    let mut refusal = JournalRefusal::admitting(&fixture, 1).await?;
    let interrupted = fixture.external_reply(&root).await;
    refusal.restore().await?;
    assert!(interrupted.is_err());
    let (key, pending, claims) = fixture.legacy_connector_pending(&root, serde_json::Value::Null).await?;
    let command: board_domain::thread::ThreadCommand = serde_json::from_value(pending["Pending"]["command"].clone())?;
    let ThreadAction::ImportConnectorReply { id, .. } = &command.action else {
        anyhow::bail!("public import must preserve its connector command");
    };
    assert_eq!(fixture.store.read_thread(BOARD, &fixture.manager, &root).await?, before);
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "delivery:room:root",
                Some("external/pending")
            )
            .await?,
        None
    );
    let unauthorized = fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            &root,
            None,
            ThreadAction::Reply {
                id: id.clone(),
                content: Content {
                    markdown: "ordinary helper must not finish a connector command".into(),
                    ..Default::default()
                },
                labels: Default::default(),
                no_sync: None,
                reply_to: None,
                after: None,
            },
        )
        .await;
    assert!(unauthorized.is_err());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&claims.get(&key).await?.context("retained pending intent")?)?,
        pending
    );
    let other = caller(Principal::Workload("other-connector".to_owned().try_into()?));
    fixture
        .store
        .mutate_board(
            BOARD,
            &fixture.manager,
            BoardAction::Grant(Grant {
                id: "other-connector".into(),
                pattern: ChannelPattern::Exact(fixture.channel.clone()),
                grantee: Grantee::Individual(other.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post]),
            }),
        )
        .await?;
    fixture
        .store
        .pull_watchers()
        .await?
        .register_with_sync(
            BOARD,
            &other.access,
            Default::default(),
            0,
            None,
            vec![SyncRegistration {
                key: KEY.into(),
                platform: "fixture".into(),
            }],
        )
        .await?;
    assert!(fixture.external_reply_as(&root, &other).await.is_err());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&claims.get(&key).await?.context("retained pending intent")?)?,
        pending
    );
    fixture
        .store
        .pull_watchers()
        .await?
        .register_with_sync(BOARD, &fixture.connector.access, Default::default(), 0, None, vec![])
        .await?;
    assert!(fixture.external_reply(&root).await.is_err());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&claims.get(&key).await?.context("retained pending intent")?)?,
        pending
    );
    assert_eq!(fixture.store.read_thread(BOARD, &fixture.manager, &root).await?, before);
    fixture
        .store
        .pull_watchers()
        .await?
        .register_with_sync(
            BOARD,
            &fixture.connector.access,
            Default::default(),
            0,
            None,
            vec![SyncRegistration {
                key: KEY.into(),
                platform: "fixture".into(),
            }],
        )
        .await?;
    let recovered = fixture.external_reply(&root).await?;
    assert_eq!(&recovered.message_id, id);
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "delivery:room:root",
                Some("external/pending")
            )
            .await?,
        Some((root.clone(), id.clone()))
    );
    assert!(
        claims.get(&key).await?.is_none(),
        "a finished legacy claim is drained, not rewritten"
    );
    assert_eq!(
        fixture
            .store
            .read_thread(BOARD, &fixture.manager, &root)
            .await?
            .messages
            .len(),
        before.messages.len() + 1
    );
    Ok(())
}

#[tokio::test]
async fn pending_intake_reply_needs_a_current_lease_for_its_original_inbox_event() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.imported().await?;
    let leased = fixture.lease_reply_event(1).await?;
    let intake = fixture.intake(&leased).await?;
    let before = fixture.store.read_thread(BOARD, &fixture.manager, &root).await?;
    let mut refusal = JournalRefusal::admitting(&fixture, 1).await?;
    let interrupted = Box::pin(fixture.external_reply_scoped(&root, &intake)).await;
    refusal.restore().await?;
    assert!(interrupted.is_err());
    let (key, pending, claims) = fixture
        .legacy_connector_pending(&root, serde_json::json!({"id": leased.event.id, "key": KEY, "channel": "delivery:room", "thread": "delivery:room:root"}))
        .await?;
    assert!(pending["Pending"]["intake"].is_object());
    assert!(
        fixture.external_reply(&root).await.is_err(),
        "an unscoped retry must not bypass the queued lease requirement"
    );
    assert!(
        fixture
            .store
            .admit_connector_intake(
                BOARD,
                &fixture.connector,
                KEY,
                InboxLease {
                    id: &leased.event.id,
                    lease: "invalid-lease"
                }
            )
            .await
            .is_err()
    );
    let queue = fixture.store.pull_watchers().await?;
    let now: u64 = chrono::Utc::now().timestamp_millis().try_into()?;
    queue
        .ack_inbox(
            BOARD,
            &fixture.connector.access.principal,
            KEY,
            InboxAck {
                id: &leased.event.id,
                lease: &leased.lease,
                disposition: InboxDisposition::Retry,
            },
            now,
        )
        .await?;
    assert!(
        Box::pin(fixture.external_reply_scoped(&root, &intake)).await.is_err(),
        "the acknowledged lease must not finish its pending command"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&claims.get(&key).await?.context("retained pending intent")?)?,
        pending
    );
    assert_eq!(fixture.store.read_thread(BOARD, &fixture.manager, &root).await?, before);
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "delivery:room:root",
                Some("external/pending")
            )
            .await?,
        None
    );
    let fresh = queue
        .pull_inbox(BOARD, &fixture.connector.access.principal, KEY, 1, now + 1_001)
        .await?
        .into_iter()
        .next()
        .context("reissued lease")?;
    assert_eq!(fresh.event.id, leased.event.id);
    let fresh_intake = fixture.intake(&fresh).await?;
    let recovered = Box::pin(fixture.external_reply_scoped(&root, &fresh_intake)).await?;
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "delivery:room:root",
                Some("external/pending")
            )
            .await?,
        Some((root, recovered.message_id))
    );
    Ok(())
}

#[tokio::test]
async fn another_valid_inbox_event_cannot_finish_a_pending_intake_reply() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.imported().await?;
    let leased = fixture.lease_reply_event(2).await?;
    let intake = fixture.intake(&leased).await?;
    let before = fixture.store.read_thread(BOARD, &fixture.manager, &root).await?;
    let mut refusal = JournalRefusal::admitting(&fixture, 1).await?;
    let interrupted = Box::pin(fixture.external_reply_scoped(&root, &intake)).await;
    refusal.restore().await?;
    assert!(interrupted.is_err());
    let (key, pending, claims) = fixture
        .legacy_connector_pending(&root, serde_json::json!({"id": leased.event.id, "key": KEY, "channel": "delivery:room", "thread": "delivery:room:root"}))
        .await?;
    let queue = fixture.store.pull_watchers().await?;
    let now: u64 = chrono::Utc::now().timestamp_millis().try_into()?;
    queue
        .ack_inbox(
            BOARD,
            &fixture.connector.access.principal,
            KEY,
            InboxAck {
                id: &leased.event.id,
                lease: &leased.lease,
                disposition: InboxDisposition::Complete,
            },
            now,
        )
        .await?;
    let other = queue
        .pull_inbox(BOARD, &fixture.connector.access.principal, KEY, 1, now)
        .await?
        .into_iter()
        .next()
        .context("another event on the same external thread")?;
    assert_ne!(other.event.id, leased.event.id);
    let other_intake = fixture.intake(&other).await?;
    assert!(
        Box::pin(fixture.external_reply_scoped(&root, &other_intake))
            .await
            .is_err(),
        "a different valid event must preserve the original intent"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&claims.get(&key).await?.context("retained pending intent")?)?,
        pending
    );
    assert_eq!(fixture.store.read_thread(BOARD, &fixture.manager, &root).await?, before);
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "delivery:room:root",
                Some("external/pending")
            )
            .await?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn ordinary_pending_reply_recovery_preserves_the_native_message_claim_protocol() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native().await?;
    let id = format!("msg-{}", Ulid::new().to_string().to_ascii_lowercase());
    let action = ThreadAction::Reply {
        id: id.clone(),
        content: Content {
            markdown: "recoverable native reply".into(),
            ..Default::default()
        },
        labels: Default::default(),
        no_sync: None,
        reply_to: None,
        after: None,
    };
    let mut refusal = JournalRefusal::start(&fixture).await?;
    let interrupted = fixture
        .store
        .write_message(BOARD, &fixture.manager, &root, None, action.clone())
        .await;
    refusal.restore().await?;
    assert!(interrupted.is_err());
    let command = serde_json::json!({
        "can_write_locked": true,
        "actor_is_workload": false,
        "thread_id": root,
        "actor": "manager",
        "idempotency_key": null,
        "action": {"op": "reply", "id": id, "after": null, "content": {"markdown": "recoverable native reply"}, "labels": {}}
    });
    let (key, _, claims) = fixture.plant_pending(&root, command, serde_json::Value::Null).await?;
    let recovered = fixture
        .store
        .write_message(BOARD, &fixture.manager, &root, None, action)
        .await?;
    assert_eq!(recovered.message_id, id);
    assert!(
        claims.get(&key).await?.is_none(),
        "a finished legacy claim is drained, not rewritten"
    );
    assert_eq!(
        fixture
            .store
            .read_thread(BOARD, &fixture.manager, &root)
            .await?
            .messages
            .len(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn generic_delivery_preserves_implicit_origins_all_receipts_and_restart_status() -> anyhow::Result<()> {
    let mut fixture = Fixture::start().await?;
    let root = fixture.imported().await?;
    let source = "delivery:room:root";
    let initial = fixture
        .store
        .connector_thread_link(BOARD, &fixture.connector, &root)
        .await?;
    assert_eq!(initial.root, root);
    assert_eq!(initial.channel, fixture.channel);
    assert_eq!(initial.targets, [source]);
    assert_eq!(initial.external.get(source).map(String::as_str), Some(source));
    let copies = fixture
        .store
        .connector_copies(BOARD, &fixture.connector, std::slice::from_ref(&root))
        .await?;
    assert_eq!(copies[&root][source].message, "external/root");
    let target = "delivery:destination";
    assert_eq!(
        fixture.attach(&root, target, ConnectorTargetKind::Channel).await?,
        ConnectorAttachmentOutcome::Attached
    );
    assert_eq!(
        fixture.attach(&root, target, ConnectorTargetKind::Channel).await?,
        ConnectorAttachmentOutcome::Existing
    );
    fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            ConnectorReceiptInput::Failed {
                message: root.clone(),
                target: target.into(),
                error: "temporary refusal".into(),
            },
        )
        .await?;
    let receipt = ConnectorReceiptInput::Message {
        message: root.clone(),
        target: target.into(),
        external: ConnectorCopyInput {
            thread: "delivery:destination:new-thread".into(),
            message: "posted/root".into(),
        },
        files: ConnectorFilesInput::Unspecified,
    };
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, receipt.clone())
        .await?;
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, receipt)
        .await?;
    fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            ConnectorReceiptInput::Files {
                message: root.clone(),
                target: target.into(),
                files: ConnectorFilesInput::Refused,
            },
        )
        .await?;
    fixture.broker = fixture.broker.restart().await;
    fixture.store = Store::open(fixture.broker.jetstream().await).await?;
    let stored = fixture
        .store
        .connector_thread_link(BOARD, &fixture.connector, &root)
        .await?;
    assert_eq!(
        stored.external.get(target).map(String::as_str),
        Some("delivery:destination:new-thread")
    );
    let copies = fixture
        .store
        .connector_copies(BOARD, &fixture.connector, std::slice::from_ref(&root))
        .await?;
    assert_eq!(copies[&root][target].thread, "delivery:destination:new-thread");
    assert_eq!(copies[&root][target].message, "posted/root");
    assert_eq!(copies[&root][target].files, Some(None));
    let conflicting = fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            ConnectorReceiptInput::Message {
                message: root.clone(),
                target: target.into(),
                external: ConnectorCopyInput {
                    thread: "delivery:destination:new-thread".into(),
                    message: "different-copy".into(),
                },
                files: ConnectorFilesInput::Unspecified,
            },
        )
        .await;
    assert!(conflicting.is_err());
    Ok(())
}

#[tokio::test]
async fn channel_targets_span_roots_but_external_threads_have_one_durable_owner() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let left = fixture.native().await?;
    let right = fixture.native().await?;
    let target = "delivery:destination";
    fixture.attach(&left, target, ConnectorTargetKind::Channel).await?;
    fixture.attach(&right, target, ConnectorTargetKind::Channel).await?;
    let receipt = |message: &str| ConnectorReceiptInput::Message {
        message: message.into(),
        target: target.into(),
        external: ConnectorCopyInput {
            thread: "delivery:destination:unique-thread".into(),
            message: "same-platform-message".into(),
        },
        files: ConnectorFilesInput::Unspecified,
    };
    let (a, b) = tokio::join!(
        fixture
            .store
            .record_connector_receipt(BOARD, &fixture.connector, receipt(&left)),
        fixture
            .store
            .record_connector_receipt(BOARD, &fixture.connector, receipt(&right))
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let (winner, loser, error) = if a.is_ok() {
        (&left, &right, b.unwrap_err())
    } else {
        (&right, &left, a.unwrap_err())
    };
    assert!(
        matches!(
            error.downcast_ref::<ConnectorDeliveryError>(),
            Some(ConnectorDeliveryError::AlreadySynced)
        ),
        "{error:?}"
    );
    fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            winner,
            None,
            ThreadAction::Delete {
                id: winner.clone(),
                if_revision: None,
            },
        )
        .await?;
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    let denied = reopened
        .record_connector_receipt(BOARD, &fixture.connector, receipt(loser))
        .await
        .unwrap_err();
    assert!(matches!(
        denied.downcast_ref::<ConnectorDeliveryError>(),
        Some(ConnectorDeliveryError::AlreadySynced)
    ));
    Ok(())
}

#[tokio::test]
async fn generic_import_cannot_reclaim_an_existing_copy_thread() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native().await?;
    let external = "delivery:room:occupied";
    fixture.attach(&root, external, ConnectorTargetKind::Thread).await?;
    let imported = fixture.imported_at(external, None, "occupied-import").await;
    assert!(
        imported.is_err(),
        "an import must not create a second native root for an owned external thread"
    );
    assert_eq!(
        fixture
            .store
            .find_connector_root(BOARD, &fixture.connector, external, None)
            .await?,
        Some((root.clone(), root))
    );
    Ok(())
}

#[tokio::test]
async fn copy_and_subthread_aliases_resolve_to_the_canonical_native_message() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native().await?;
    let target = "delivery:destination";
    let external = "delivery:destination:copied";
    fixture.attach(&root, target, ConnectorTargetKind::Channel).await?;
    fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            ConnectorReceiptInput::Message {
                message: root.clone(),
                target: target.into(),
                external: ConnectorCopyInput {
                    thread: external.into(),
                    message: "copied/root".into(),
                },
                files: ConnectorFilesInput::Unspecified,
            },
        )
        .await?;
    assert_eq!(
        fixture
            .store
            .find_connector_root(BOARD, &fixture.connector, external, Some("copied/root"))
            .await?,
        Some((root.clone(), root.clone()))
    );
    let imported = fixture
        .imported_at(
            "delivery:room:primary",
            Some("delivery:room:primary:subthread"),
            "subthread-import",
        )
        .await?;
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "delivery:room:primary:subthread",
                Some("external/root")
            )
            .await?,
        Some((imported.clone(), imported))
    );
    Ok(())
}

#[tokio::test]
async fn import_and_delivery_commit_only_the_native_thread_subject() -> anyhow::Result<()> {
    let mut fixture = Fixture::start().await?;
    let competitor = fixture.native().await?;
    let stream = fixture.broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
    let before = stream.get_info().await?.state.last_sequence;
    let root = fixture.imported().await?;
    let external = "delivery:destination:copied";
    let interrupted = "delivery:destination:interrupted";
    let mut refusal = JournalRefusal::start(&fixture).await?;
    let refused = fixture
        .attach(&competitor, interrupted, ConnectorTargetKind::Thread)
        .await;
    refusal.restore().await?;
    assert!(refused.is_err());
    // The refused append left no Thread event, so the lookup index holds no claim.
    assert_eq!(
        fixture
            .store
            .find_connector_root(BOARD, &fixture.connector, interrupted, None)
            .await?,
        None
    );
    // The reservation landed before the refused append; the same owner retrying completes it.
    fixture
        .attach(&competitor, interrupted, ConnectorTargetKind::Thread)
        .await?;
    assert_eq!(
        fixture
            .store
            .find_connector_root(BOARD, &fixture.connector, interrupted, None)
            .await?,
        Some((competitor.clone(), competitor.clone()))
    );

    fixture.attach(&root, external, ConnectorTargetKind::Thread).await?;
    let after = stream.get_info().await?.state.last_sequence;
    let subject = format!("trogonai.board.v1.events.{BOARD}.thread.{root}");
    let competitor_subject = format!("trogonai.board.v1.events.{BOARD}.thread.{competitor}");
    let reservations = format!("trogonai.board.v1.events.{BOARD}.reservation.res-");
    assert!(after >= before + 2);
    let mut reserved = 0;
    let mut thread_events = 0;
    for sequence in before + 1..=after {
        let landed = stream.get_raw_message(sequence).await?.subject.to_string();
        // Request bindings are their own idempotency aggregate; skip them.
        if landed.starts_with("trogonai.board.v1.events.tenant.requests.") {
            continue;
        }
        // Each append targets exactly one subject: the thread being written or the reservation guarding
        // the location it claims.
        if landed.starts_with(&reservations) {
            reserved += 1;
        } else {
            assert!(landed == subject || landed == competitor_subject, "{landed}");
            thread_events += 1;
        }
    }
    assert!(reserved >= 2);
    assert!(thread_events >= 2);

    fixture.broker = fixture.broker.restart().await;
    fixture.store = Store::open(fixture.broker.jetstream().await).await?;
    let retry = fixture
        .attach(&competitor, external, ConnectorTargetKind::Thread)
        .await
        .unwrap_err();
    assert!(matches!(
        retry.downcast_ref::<ConnectorDeliveryError>(),
        Some(ConnectorDeliveryError::AlreadySynced)
    ));
    for (target, message) in [("delivery:room:root", Some("external/root")), (external, None)] {
        assert_eq!(
            fixture
                .store
                .find_connector_root(BOARD, &fixture.connector, target, message)
                .await?,
            Some((root.clone(), root.clone()))
        );
    }
    Ok(())
}

#[tokio::test]
async fn import_and_receipt_share_one_atomic_external_thread_claim() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native().await?;
    let external = "delivery:room:racing";
    let (imported, attached) = tokio::join!(
        fixture.imported_at(external, None, "racing-import"),
        fixture.attach(&root, external, ConnectorTargetKind::Thread)
    );
    assert_eq!(
        usize::from(imported.is_ok()) + usize::from(attached.is_ok()),
        1,
        "import and receipt must not both own the same external thread"
    );
    let expected = imported.unwrap_or(root);
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    assert_eq!(
        reopened
            .find_connector_root(BOARD, &fixture.connector, external, None)
            .await?,
        Some((expected.clone(), expected))
    );
    Ok(())
}

#[tokio::test]
async fn connector_receipt_kinds_keep_their_first_payload_and_project_in_first_arrival_order() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native().await?;
    let target = "delivery:first-wins";
    fixture.attach(&root, target, ConnectorTargetKind::Channel).await?;
    let failure = |error: &str| ConnectorReceiptInput::Failed {
        message: root.clone(),
        target: target.into(),
        error: error.into(),
    };
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, failure("first failure"))
        .await?;
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, failure("changed failure"))
        .await?;
    let Principal::Workload(owner) = &fixture.connector.access.principal else {
        unreachable!()
    };
    assert_eq!(
        fixture
            .store
            .read_thread(BOARD, &fixture.connector, &root)
            .await?
            .connector_delivery
            .failures(
                &trogonai_proto::board::v1::PrincipalId {
                    value: owner.as_str().to_owned(),
                },
                &root,
            )
            .values()
            .next()
            .map(String::as_str),
        Some("first failure")
    );
    let success = |files| ConnectorReceiptInput::Message {
        message: root.clone(),
        target: target.into(),
        external: ConnectorCopyInput {
            thread: "delivery:first-wins:thread".into(),
            message: "external/first-wins".into(),
        },
        files,
    };
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, success(ConnectorFilesInput::Refused))
        .await?;
    assert!(
        fixture
            .store
            .read_thread(BOARD, &fixture.connector, &root)
            .await?
            .connector_delivery
            .failures(
                &trogonai_proto::board::v1::PrincipalId {
                    value: owner.as_str().to_owned(),
                },
                &root,
            )
            .is_empty()
    );
    fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            success(ConnectorFilesInput::Sent(vec!["ignored-message-replay".into()])),
        )
        .await?;
    let files = |ids| ConnectorReceiptInput::Files {
        message: root.clone(),
        target: target.into(),
        files: ConnectorFilesInput::Sent(ids),
    };
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, files(vec!["first-file".into()]))
        .await?;
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, files(vec!["ignored-files-replay".into()]))
        .await?;
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, failure("third failure"))
        .await?;
    let copies = fixture
        .store
        .connector_copies(BOARD, &fixture.connector, std::slice::from_ref(&root))
        .await?;
    assert_eq!(copies[&root][target].files, Some(Some(vec!["first-file".into()])));
    assert!(
        fixture
            .store
            .read_thread(BOARD, &fixture.connector, &root)
            .await?
            .connector_delivery
            .failures(
                &trogonai_proto::board::v1::PrincipalId {
                    value: owner.as_str().to_owned(),
                },
                &root,
            )
            .is_empty()
    );
    let another = fixture.native().await?;
    fixture.attach(&another, target, ConnectorTargetKind::Channel).await?;
    let initial = ConnectorReceiptInput::Message {
        message: another.clone(),
        target: target.into(),
        external: ConnectorCopyInput {
            thread: "delivery:first-wins:another-thread".into(),
            message: "external/another".into(),
        },
        files: ConnectorFilesInput::Unspecified,
    };
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, initial.clone())
        .await?;
    fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            ConnectorReceiptInput::Failed {
                message: another.clone(),
                target: target.into(),
                error: "failure after success".into(),
            },
        )
        .await?;
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, initial)
        .await?;
    assert_eq!(
        fixture
            .store
            .read_thread(BOARD, &fixture.connector, &another)
            .await?
            .connector_delivery
            .failures(
                &trogonai_proto::board::v1::PrincipalId {
                    value: owner.as_str().to_owned(),
                },
                &another,
            )
            .values()
            .next()
            .map(String::as_str),
        Some("failure after success")
    );
    Ok(())
}

#[tokio::test]
async fn retained_helper_views_keep_deleted_copy_locations_without_reviving_imports() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native().await?;
    let reply = format!("msg-{}", Ulid::new().to_string().to_ascii_lowercase());
    fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            &root,
            None,
            ThreadAction::Reply {
                id: reply.clone(),
                content: Content {
                    markdown: "native reply".into(),
                    ..Default::default()
                },
                labels: Default::default(),
                no_sync: None,
                reply_to: None,
                after: None,
            },
        )
        .await?;
    let target = "delivery:retained";
    let external = "delivery:retained:thread";
    fixture.attach(&root, target, ConnectorTargetKind::Channel).await?;
    for (native, external_message) in [(&root, "root"), (&reply, "reply")] {
        fixture
            .store
            .record_connector_receipt(
                BOARD,
                &fixture.connector,
                ConnectorReceiptInput::Message {
                    message: native.clone(),
                    target: target.into(),
                    external: ConnectorCopyInput {
                        thread: external.into(),
                        message: external_message.into(),
                    },
                    files: ConnectorFilesInput::Unspecified,
                },
            )
            .await?;
    }
    let before = fixture
        .store
        .connector_retained_delivery(BOARD, &fixture.connector, &root)
        .await?;
    assert_eq!(before.link.targets, [target]);
    for native in [&reply, &root] {
        fixture
            .store
            .write_message(
                BOARD,
                &fixture.manager,
                &root,
                None,
                ThreadAction::Delete {
                    id: native.clone(),
                    if_revision: None,
                },
            )
            .await?;
    }
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    let retained = reopened
        .connector_retained_delivery(BOARD, &fixture.connector, &root)
        .await?;
    assert_eq!(retained.link.targets, [target]);
    assert_eq!(retained.link.external.get(target).map(String::as_str), Some(external));
    assert_eq!(
        retained.copies.get(target).map(|copy| copy.message.as_str()),
        Some("root")
    );
    assert_eq!(
        reopened
            .connector_retained_location(BOARD, &fixture.connector, external, None)
            .await?,
        Some((root.clone(), root.clone()))
    );
    assert_eq!(
        reopened
            .connector_retained_location(BOARD, &fixture.connector, external, Some("root"))
            .await?,
        Some((root.clone(), root.clone()))
    );
    assert_eq!(
        reopened
            .connector_retained_location(BOARD, &fixture.connector, external, Some("reply"))
            .await?,
        Some((root.clone(), reply.clone()))
    );
    assert_eq!(
        reopened
            .find_connector_root(BOARD, &fixture.connector, external, Some("reply"))
            .await?,
        None
    );
    assert!(
        reopened
            .connector_thread_link(BOARD, &fixture.connector, &root)
            .await
            .is_err()
    );
    let tombstones = reopened.read_thread(BOARD, &fixture.manager, &root).await?;
    assert!(tombstones.message(&root).unwrap().is_deleted());
    assert!(tombstones.message(&reply).unwrap().is_deleted());
    fixture
        .store
        .mutate_board(
            BOARD,
            &fixture.manager,
            BoardAction::SetConnectorSync(ConnectorSyncGrant {
                channel: fixture.channel.clone(),
                workload_id: "connector".to_owned().try_into()?,
                key: KEY.into(),
                enabled: false,
            }),
        )
        .await?;
    assert!(
        reopened
            .connector_retained_delivery(BOARD, &fixture.connector, &root)
            .await
            .is_err()
    );
    assert!(
        reopened
            .connector_retained_location(BOARD, &fixture.connector, external, Some("reply"))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn a_workload_reply_records_its_actor_and_connector_writes_continue() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.imported().await?;
    let id = format!("msg-{}", Ulid::new().to_string().to_ascii_lowercase());
    fixture
        .store
        .write_message(
            BOARD,
            &fixture.connector,
            &root,
            None,
            ThreadAction::Reply {
                id,
                content: Content {
                    markdown: "workload reply in an imported thread".into(),
                    ..Default::default()
                },
                labels: Default::default(),
                no_sync: None,
                reply_to: None,
                after: None,
            },
        )
        .await?;
    let stream = fixture.broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
    let reply = stream
        .get_last_raw_message_by_subject(&format!("trogonai.board.v1.events.{BOARD}.thread.{root}"))
        .await?;
    assert_eq!(
        reply.headers.get("Trogon-Header-actor").map(|actor| actor.as_str()),
        Some(fixture.connector.actor().as_str()),
        "the reply carries the actor header the connector-locations index matches"
    );
    fixture.external_reply(&root).await?;
    assert_eq!(
        fixture
            .store
            .find_connector_root(BOARD, &fixture.connector, "delivery:room:root", None)
            .await?,
        Some((root.clone(), root))
    );
    Ok(())
}
