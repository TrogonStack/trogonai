#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use anyhow::Context;
use board_domain::{
    issue::{IssueStatus, NewIssue},
    thread::ThreadError,
};
use board_runtime::{
    issue_relationships::BoardCallers,
    issues::transfers::{TransferError, test_hook::BOUND_REPLY},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use tokio::sync::Barrier;
use trogon_decider_runtime::CommandId;
use uuid::Uuid;

use board_domain::{
    board::{
        AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorSyncGrant, Grant, Grantee, Permission,
        Principal,
    },
    task::{TaskCommand, TaskStatusCase},
    thread::{
        ActorProfile, ConnectorActor, ConnectorActorKind, ConnectorOrigin, Content, ConversationAction,
        ConversationActionCase, MessageFieldExt, ThreadAction,
    },
};
use board_runtime::{
    Store, access::Caller, connector_import::ConnectorPostInput, lookup::Lookups, pull_watchers::SyncRegistration,
    test_support::Server,
};

use trogonai_board_threads_proto::threads::v1::{
    __buffa::oneof::attachment::Source, Attachment, AttachmentAvailability, ProviderSource,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::{
    __buffa::oneof::provider_file_ref::Kind, DeclaredFile, ProviderFileRef, ProviderLocation, SlackFileRef,
};

use board_runtime::connector_delivery::{
    ConnectorCopyInput, ConnectorFilesInput, ConnectorReceiptInput, ConnectorSyncCause, ConnectorTargetKind,
};

const BOARD: &str = "brd_01jd0000000000000000000000";
const KEY: &str = "generic";

fn caller(principal: Principal) -> Caller {
    Caller {
        can_create_board: matches!(principal, Principal::Person(_)),
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            role_cap: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
    }
}

fn profile(name: &str) -> ConnectorActor {
    ConnectorActor {
        handle: name.to_owned(),
        kind: ConnectorActorKind::Person.into(),
        profile: ActorProfile {
            name: name.into(),
            avatar: None,
            workflow_repository: None,
            workflow_repository_id: None,
        }
        .into(),
    }
}

struct Fixture {
    broker: Server,
    store: Store,
    connector: Caller,
    channel: ChannelPath,
}

impl Fixture {
    async fn start() -> anyhow::Result<Self> {
        let broker = Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let manager = caller(Principal::Person("manager".to_owned().try_into()?));
        let mut connector = caller(Principal::Workload("connector".to_owned().try_into()?));
        connector.access.role_cap = BTreeSet::from([Permission::Read, Permission::Post]);
        let channel: ChannelPath = "support/generic".parse()?;
        for action in [
            BoardAction::Create {
                name: "Generic connector fixture".into(),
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
                    platform: "generic-provider".into(),
                }],
            )
            .await?;
        Ok(Self {
            broker,
            store,
            connector,
            channel,
        })
    }

    fn post(&self) -> ConnectorPostInput<'_> {
        ConnectorPostInput {
            channel: &self.channel,
            key: KEY,
            from: Some(KEY),
            id: Some("generic-event"),
            author: "generic:user:external-user",
            display: profile("External author"),
            content: Content {
                markdown: "hello @[generic:user:mentioned]".into(),
                ..Default::default()
            },
            labels: [("source".to_owned(), "generic-provider".to_owned())]
                .into_iter()
                .collect(),
            no_sync: true,
            origin: Some(ConnectorOrigin {
                channel: Some("generic:room".into()),
                thread: "generic:room:discussion".into(),
                message: "message/one".into(),
                subthread: Some("generic:room:discussion:subthread".into()),
                context: Some("external context".into()),
            }),
            mentioned: BTreeMap::from([
                ("generic:user:mentioned".into(), profile("Mentioned user")),
                ("generic:user:unmentioned".into(), profile("Unmentioned user")),
            ]),
            attachments: vec![],
            links: vec![],
            reply_to: None,
            after: None,
        }
    }
}

#[tokio::test]
async fn generic_import_keeps_origin_labels_attachments_and_only_mentioned_actors_after_reopen() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let attachment = fixture
        .store
        .upload_attachment(
            BOARD,
            &fixture.connector,
            Some("source.txt"),
            Some("text/plain"),
            b"external file",
        )
        .await?;
    let mut input = fixture.post();
    input.attachments.push(attachment.id.clone());
    let imported = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, input)
        .await?;
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    let state = reopened
        .read_thread(BOARD, &fixture.connector, &imported.thread_id)
        .await?;
    let root = state.root().unwrap();
    assert_eq!(root.labels.get("source").map(String::as_str), Some("generic-provider"));
    assert_eq!(
        root.content.as_ref().unwrap().markdown,
        "hello @[connector+generic:user:mentioned]"
    );
    assert_eq!(root.content.as_ref().unwrap().attachments[0].id, attachment.id);
    let stored = root.sync_import.as_option().unwrap();
    let origin = stored.origin.as_option().unwrap();
    assert_eq!(origin.subthread.as_deref(), Some("generic:room:discussion:subthread"));
    assert_eq!(origin.context.as_deref(), Some("external context"));
    let lookups = Lookups::open(&reopened).await?;
    lookups.catch_up(BOARD).await?;
    let observations = lookups
        .actor_observations(BOARD, &fixture.connector.access, None, 100)
        .await?;
    assert!(observations.iter().any(|actor| {
        actor.id == "connector+generic:user:mentioned"
            && actor
                .profile
                .as_ref()
                .is_some_and(|profile| profile.name == "Mentioned user")
    }));
    assert!(
        !observations
            .iter()
            .any(|actor| actor.id.ends_with("generic:user:unmentioned"))
    );
    let mut retry = fixture.post();
    retry.origin = None;
    retry.labels.clear();
    retry.mentioned.clear();
    assert_eq!(
        reopened
            .import_connector_root(BOARD, &fixture.connector, retry)
            .await?
            .message_id,
        imported.message_id
    );
    Ok(())
}

#[tokio::test]
async fn generic_callback_without_origin_keeps_null_provenance_and_registration_authority() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let mut input = fixture.post();
    input.origin = None;
    input.from = None;
    let imported = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, input)
        .await?;
    let state = fixture
        .store
        .read_thread(BOARD, &fixture.connector, &imported.thread_id)
        .await?;
    let stored = state.root().unwrap().sync_import.as_option().unwrap();
    assert!(stored.origin.is_unset());
    assert!(stored.from.is_unset());
    fixture
        .store
        .pull_watchers()
        .await?
        .register_with_sync(BOARD, &fixture.connector.access, Default::default(), 0, None, vec![])
        .await?;
    assert!(
        fixture
            .store
            .import_connector_root(BOARD, &fixture.connector, fixture.post())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn generic_replies_preserve_mentions_and_reply_anchors_and_bind_client_ids_to_their_destination()
-> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let mut input = fixture.post();
    input.id = Some("generic-reply");
    input.origin = Some(ConnectorOrigin {
        channel: None,
        thread: "generic:room:discussion".into(),
        message: "message/two".into(),
        subthread: None,
        context: None,
    });
    input.content.markdown = "plain @[generic:user:mentioned] escaped \\@[generic:user:mentioned] prefixx@[generic:user:mentioned] unknown @[generic:user:missing]".into();
    input.after = Some(&root.message_id);
    let reply = fixture
        .store
        .import_connector_reply(BOARD, &fixture.connector, &root.thread_id, input)
        .await?;
    let mut nested = fixture.post();
    nested.id = Some("generic-nested");
    nested.from = None;
    nested.origin = None;
    nested.reply_to = Some(&reply.message_id);
    nested.after = Some(&reply.message_id);
    let nested = fixture
        .store
        .import_connector_reply(BOARD, &fixture.connector, &root.thread_id, nested)
        .await?;
    let state = fixture
        .store
        .read_thread(BOARD, &fixture.connector, &root.thread_id)
        .await?;
    assert_eq!(
        state
            .message(&reply.message_id)
            .unwrap()
            .content
            .as_ref()
            .unwrap()
            .markdown,
        "plain @[connector+generic:user:mentioned] escaped \\@[generic:user:mentioned] prefixx@[generic:user:mentioned] unknown @[connector+generic:user:missing]"
    );
    assert_eq!(
        state.message(&nested.message_id).unwrap().reply_to.as_deref(),
        Some(reply.message_id.as_str())
    );
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "generic:room:discussion",
                Some("message/two")
            )
            .await?,
        Some((root.thread_id.clone(), reply.message_id.clone()))
    );
    assert_eq!(
        fixture
            .store
            .find_connector_post(BOARD, &fixture.connector, "generic-nested")
            .await?,
        Some((root.thread_id.clone(), nested.message_id))
    );
    let mut conflicting = fixture.post();
    conflicting.id = Some("generic-nested");
    conflicting.origin = None;
    conflicting.from = None;
    assert!(
        fixture
            .store
            .import_connector_reply(BOARD, &fixture.connector, &root.thread_id, conflicting)
            .await
            .is_err()
    );
    let mut wrong_place = fixture.post();
    wrong_place.id = Some("generic-reply");
    wrong_place.origin = None;
    assert!(
        fixture
            .store
            .import_connector_root(BOARD, &fixture.connector, wrong_place)
            .await
            .is_err()
    );
    let mut no_id = fixture.post();
    no_id.id = None;
    no_id.origin = None;
    no_id.from = None;
    let first = fixture
        .store
        .import_connector_reply(BOARD, &fixture.connector, &root.thread_id, no_id)
        .await?;
    let mut no_id = fixture.post();
    no_id.id = None;
    no_id.origin = None;
    no_id.from = None;
    let second = fixture
        .store
        .import_connector_reply(BOARD, &fixture.connector, &root.thread_id, no_id)
        .await?;
    assert_ne!(first.message_id, second.message_id);
    let mut narrowed = fixture.connector.clone();
    narrowed.access.delegated_cap = Some(fixture.connector.access.role_cap.clone());
    assert!(
        fixture
            .store
            .find_connector_post(BOARD, &narrowed, "generic-nested")
            .await
            .is_err()
    );
    Ok(())
}

use board_runtime::connector_change::{
    ConnectorChangeInput, ConnectorMutationInput, ConnectorReaction, ConnectorTargetInput,
};

fn change(change: ConnectorMutationInput) -> ConnectorChangeInput<'static> {
    ConnectorChangeInput {
        source_context: None,
        key: KEY,
        from: Some(KEY),
        author: "generic:system",
        display: profile("Connector system"),
        target: ConnectorTargetInput::Origin {
            thread: "generic:room:discussion",
            message: "message/one",
        },
        change,
    }
}

#[tokio::test]
async fn generic_origin_edit_keeps_the_real_connector_actor_and_the_import_author() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let revision = fixture
        .store
        .read_thread_history(BOARD, &fixture.connector, &root.thread_id)
        .await?
        .messages[&root.message_id]
        .revision;
    let changed = fixture
        .store
        .change_connector_message(
            BOARD,
            &fixture.connector,
            change(ConnectorMutationInput::Edit {
                content: Content {
                    markdown: "Changed by connector".into(),
                    ..Default::default()
                },
                revision: Some(revision),
                mentioned: Default::default(),
            }),
        )
        .await?;
    assert_eq!(changed.as_deref(), Some(root.message_id.as_str()));
    let state = fixture
        .store
        .read_thread(BOARD, &fixture.connector, &root.thread_id)
        .await?;
    assert_eq!(state.root().unwrap().author, "connector+generic:user:external-user");
    assert_eq!(
        state.root().unwrap().content.as_ref().unwrap().markdown,
        "Changed by connector"
    );
    let events = board_runtime::feed::Feed::new(&fixture.store)
        .read(
            BOARD,
            &fixture.connector.access,
            None,
            &board_runtime::feed::EventFilter {
                kinds: ["message.edited".into()].into(),
                ..Default::default()
            },
            10,
        )
        .await?;
    let board_runtime::feed::FeedPayload::Thread(event) = &events[0].event else {
        panic!("expected edit event");
    };
    assert_eq!(event.actor, "connector+generic:system");
    assert_eq!(event.sync_from.as_option().map(|key| key.value.as_str()), Some(KEY));
    Ok(())
}

#[tokio::test]
async fn generic_origin_system_delete_is_idempotent_and_retains_the_import_mapping() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let revision = fixture
        .store
        .read_thread_history(BOARD, &fixture.connector, &root.thread_id)
        .await?
        .messages[&root.message_id]
        .revision;
    assert_eq!(
        fixture
            .store
            .change_connector_message(
                BOARD,
                &fixture.connector,
                change(ConnectorMutationInput::Delete {
                    revision: Some(revision)
                })
            )
            .await?,
        Some(root.message_id.clone())
    );
    assert!(
        fixture
            .store
            .thread_state(BOARD, &root.thread_id)
            .await?
            .root()
            .unwrap()
            .is_deleted()
    );
    assert_eq!(
        fixture
            .store
            .change_connector_message(
                BOARD,
                &fixture.connector,
                change(ConnectorMutationInput::Delete { revision: None })
            )
            .await?,
        Some(root.message_id)
    );
    Ok(())
}

#[tokio::test]
async fn generic_origin_reactions_preserve_the_platform_reactor_without_requiring_native_react_role()
-> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    fixture
        .store
        .change_connector_message(
            BOARD,
            &fixture.connector,
            change(ConnectorMutationInput::React {
                emoji: "👍".to_owned().try_into()?,
                change: ConnectorReaction::Add,
            }),
        )
        .await?;
    let state = fixture
        .store
        .read_thread(BOARD, &fixture.connector, &root.thread_id)
        .await?;
    assert!(
        state
            .conversation()
            .reactions
            .iter()
            .find(|saved| saved.message_id == root.message_id)
            .and_then(|saved| saved.reactions.iter().find(|reaction| reaction.content == "thumbs_up"))
            .and_then(|reaction| reaction.actors.as_option())
            .is_some_and(|actors| actors.values.iter().any(|actor| actor == "connector+generic:system"))
    );
    Ok(())
}

#[tokio::test]
async fn generic_origin_labels_compare_and_swap_under_connector_channel_authority() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    fixture
        .store
        .change_connector_message(
            BOARD,
            &fixture.connector,
            change(ConnectorMutationInput::Labels {
                changes: BTreeMap::from([("state".into(), Some("review".into()))]),
                expected: BTreeMap::from([("state".into(), None)]),
            }),
        )
        .await?;
    assert_eq!(
        fixture
            .store
            .read_thread(BOARD, &fixture.connector, &root.thread_id)
            .await?
            .root()
            .unwrap()
            .labels
            .as_option()
            .unwrap()
            .get("state")
            .map(String::as_str),
        Some("review")
    );
    assert!(
        fixture
            .store
            .change_connector_message(
                BOARD,
                &fixture.connector,
                change(ConnectorMutationInput::Labels {
                    changes: BTreeMap::from([("state".into(), Some("done".into()))]),
                    expected: BTreeMap::from([("state".into(), None)])
                })
            )
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn generic_origin_link_refresh_preserves_content_revision() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let link = board_domain::thread::ConnectorLink {
        url: "https://example.invalid/thread".into(),
        message: None,
        snapshot: Default::default(),
        unavailable: None,
    };
    fixture
        .store
        .change_connector_message(
            BOARD,
            &fixture.connector,
            change(ConnectorMutationInput::Links { links: vec![link] }),
        )
        .await?;
    let state = fixture
        .store
        .read_thread(BOARD, &fixture.connector, &root.thread_id)
        .await?;
    assert_eq!(
        state.root().unwrap().connector_links()[0].url,
        "https://example.invalid/thread"
    );
    assert_eq!(state.root().unwrap().revision, 1);
    Ok(())
}

#[tokio::test]
async fn generic_changes_hold_another_owners_claim_and_respect_revision_and_lock_fences() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let revision = fixture
        .store
        .read_thread_history(BOARD, &fixture.connector, &root.thread_id)
        .await?
        .messages[&root.message_id]
        .revision;
    let manager = caller(Principal::Person("manager".to_owned().try_into()?));
    fixture
        .store
        .write_message(BOARD, &manager, &root.thread_id, None, ThreadAction::AttachTask)
        .await?;
    fixture
        .store
        .write_message(
            BOARD,
            &manager,
            &root.thread_id,
            None,
            ThreadAction::Task {
                command: TaskCommand::Claim { lease_ms: 60_000 },
                now_ms: 0,
            },
        )
        .await?;
    assert!(matches!(
        fixture
            .store
            .thread_state(BOARD, &root.thread_id)
            .await?
            .task()
            .unwrap()
            .status()
            .case(),
        Some(TaskStatusCase::Claimed(_))
    ));
    fixture
        .store
        .change_connector_message(
            BOARD,
            &fixture.connector,
            change(ConnectorMutationInput::Edit {
                content: Content {
                    markdown: "Provider edit holds native claim".into(),
                    ..Default::default()
                },
                revision: None,
                mentioned: Default::default(),
            }),
        )
        .await?;
    let state = fixture.store.thread_state(BOARD, &root.thread_id).await?;
    assert!(matches!(
        state.task().unwrap().status().case(),
        Some(TaskStatusCase::Blocked(_))
    ));
    assert!(
        fixture
            .store
            .write_message(
                BOARD,
                &manager,
                &root.thread_id,
                None,
                ThreadAction::Task {
                    command: TaskCommand::Renew {
                        epoch: 1,
                        lease_ms: 60_000
                    },
                    now_ms: 0
                }
            )
            .await
            .is_err()
    );
    assert!(
        fixture
            .store
            .change_connector_message(
                BOARD,
                &fixture.connector,
                change(ConnectorMutationInput::Edit {
                    content: Content {
                        markdown: "Stale edit".into(),
                        ..Default::default()
                    },
                    revision: Some(revision),
                    mentioned: Default::default()
                })
            )
            .await
            .is_err()
    );
    fixture
        .store
        .write_message(
            BOARD,
            &manager,
            &root.thread_id,
            None,
            ThreadAction::Collaborate(ConversationAction {
                action: Some(ConversationActionCase::Lock(Box::new(
                    trogonai_board_threads_proto::threads::v1::ConversationLock { reason: None },
                ))),
            }),
        )
        .await?;
    assert!(
        fixture
            .store
            .change_connector_message(
                BOARD,
                &fixture.connector,
                change(ConnectorMutationInput::Edit {
                    content: Content {
                        markdown: "Locked edit".into(),
                        ..Default::default()
                    },
                    revision: None,
                    mentioned: Default::default()
                })
            )
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn generic_changes_do_not_expand_to_ordinary_messages_or_other_actors_and_lose_authority_on_revocation()
-> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let mut by_id = change(ConnectorMutationInput::Delete { revision: None });
    by_id.target = ConnectorTargetInput::Message(&root.message_id);
    assert!(
        fixture
            .store
            .change_connector_message(BOARD, &fixture.connector, by_id)
            .await
            .is_err()
    );
    let ordinary = fixture
        .store
        .write_message(
            BOARD,
            &fixture.connector,
            "thr_01jd0000000000000000000007",
            None,
            ThreadAction::Post {
                channel: fixture.channel.as_str().into(),
                content: Content {
                    markdown: "Native content".into(),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        )
        .await?;
    let mut forged = change(ConnectorMutationInput::Delete { revision: None });
    forged.target = ConnectorTargetInput::Message(&ordinary.message_id);
    assert!(
        fixture
            .store
            .change_connector_message(BOARD, &fixture.connector, forged)
            .await
            .is_err()
    );
    let mut foreign_actor = change(ConnectorMutationInput::Delete { revision: None });
    foreign_actor.author = "different:system";
    assert!(
        fixture
            .store
            .change_connector_message(BOARD, &fixture.connector, foreign_actor)
            .await
            .is_err()
    );
    let mut delegated = fixture.connector.clone();
    delegated.access.delegated_cap = Some(delegated.access.role_cap.clone());
    assert!(
        fixture
            .store
            .change_connector_message(
                BOARD,
                &delegated,
                change(ConnectorMutationInput::Delete { revision: None })
            )
            .await
            .is_err()
    );
    fixture
        .store
        .pull_watchers()
        .await?
        .register_with_sync(BOARD, &fixture.connector.access, Default::default(), 0, None, vec![])
        .await?;
    assert!(
        fixture
            .store
            .change_connector_message(
                BOARD,
                &fixture.connector,
                change(ConnectorMutationInput::Delete { revision: None })
            )
            .await
            .is_err()
    );
    assert!(
        !fixture
            .store
            .thread_state(BOARD, &root.thread_id)
            .await?
            .root()
            .unwrap()
            .is_deleted()
    );
    assert!(
        !fixture
            .store
            .thread_state(BOARD, &ordinary.thread_id)
            .await?
            .root()
            .unwrap()
            .is_deleted()
    );
    Ok(())
}

#[tokio::test]
async fn generic_wire_revisions_follow_content_changes_through_native_task_updates() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let before = fixture
        .store
        .read_thread_history(BOARD, &fixture.connector, &root.thread_id)
        .await?
        .messages[&root.message_id]
        .revision;
    let manager = caller(Principal::Person("manager".to_owned().try_into()?));
    fixture
        .store
        .write_message(BOARD, &manager, &root.thread_id, None, ThreadAction::AttachTask)
        .await?;
    fixture
        .store
        .write_message(
            BOARD,
            &manager,
            &root.thread_id,
            None,
            ThreadAction::Task {
                command: TaskCommand::Claim { lease_ms: 60_000 },
                now_ms: 0,
            },
        )
        .await?;
    let history = fixture
        .store
        .read_thread_history(BOARD, &fixture.connector, &root.thread_id)
        .await?;
    assert_eq!(history.messages[&root.message_id].revision, before);
    assert_ne!(history.state.root().unwrap().revision, before);
    let changed = fixture
        .store
        .change_connector_message(
            BOARD,
            &fixture.connector,
            change(ConnectorMutationInput::Edit {
                content: Content {
                    markdown: "Edit at the public content revision".into(),
                    ..Default::default()
                },
                revision: Some(before),
                mentioned: Default::default(),
            }),
        )
        .await?;
    assert_eq!(changed.as_deref(), Some(root.message_id.as_str()));
    let after = fixture
        .store
        .read_thread_history(BOARD, &fixture.connector, &root.thread_id)
        .await?
        .messages[&root.message_id]
        .revision;
    assert_ne!(after, before);
    assert!(
        fixture
            .store
            .change_connector_message(
                BOARD,
                &fixture.connector,
                change(ConnectorMutationInput::Edit {
                    content: Content {
                        markdown: "Reject the stale public revision".into(),
                        ..Default::default()
                    },
                    revision: Some(before),
                    mentioned: Default::default()
                })
            )
            .await
            .is_err()
    );
    Ok(())
}

impl Fixture {
    async fn native_copy(&self) -> anyhow::Result<String> {
        let root = "thr_01jd0000000000000000000009";
        let manager = caller(Principal::Person("manager".to_owned().try_into()?));
        self.store
            .write_message(
                BOARD,
                &manager,
                root,
                None,
                board_domain::thread::ThreadAction::Post {
                    channel: self.channel.as_str().into(),
                    content: Content {
                        markdown: "Native original".into(),
                        ..Default::default()
                    },
                    labels: Default::default(),
                },
            )
            .await?;
        self.store
            .record_connector_receipt(
                BOARD,
                &self.connector,
                ConnectorReceiptInput::Thread {
                    message: root.into(),
                    target: "generic:room".into(),
                    target_kind: ConnectorTargetKind::Channel,
                    cause: ConnectorSyncCause::Config,
                },
            )
            .await?;
        self.store
            .record_connector_receipt(
                BOARD,
                &self.connector,
                ConnectorReceiptInput::Message {
                    message: root.into(),
                    target: "generic:room".into(),
                    external: ConnectorCopyInput {
                        thread: "generic:copied-thread".into(),
                        message: "copy/root".into(),
                    },
                    files: ConnectorFilesInput::Unspecified,
                },
            )
            .await?;
        Ok(root.into())
    }
}

#[tokio::test]
async fn generic_changes_resolve_an_origin_without_a_message_to_its_imported_root() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let mut edit = change(ConnectorMutationInput::Edit {
        content: Content {
            markdown: "Edited by root origin".into(),
            ..Default::default()
        },
        revision: None,
        mentioned: Default::default(),
    });
    edit.target = ConnectorTargetInput::RootOrigin("generic:room:discussion");
    assert_eq!(
        fixture
            .store
            .change_connector_message(BOARD, &fixture.connector, edit)
            .await?,
        Some(root.message_id)
    );
    Ok(())
}

#[tokio::test]
async fn generic_changes_use_confirmed_copy_identity_without_changing_native_authorship() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native_copy().await?;
    let mut edit = change(ConnectorMutationInput::Edit {
        content: Content {
            markdown: "Provider edit of native copy".into(),
            ..Default::default()
        },
        revision: None,
        mentioned: Default::default(),
    });
    edit.target = ConnectorTargetInput::Origin {
        thread: "generic:copied-thread",
        message: "copy/root",
    };
    assert_eq!(
        fixture
            .store
            .change_connector_message(BOARD, &fixture.connector, edit)
            .await?,
        Some(root.clone())
    );
    let state = fixture.store.thread_state(BOARD, &root).await?;
    assert_eq!(state.root().unwrap().author, "manager");
    assert_eq!(
        state.root().unwrap().content.as_ref().unwrap().markdown,
        "Provider edit of native copy"
    );
    let mut unknown = change(ConnectorMutationInput::Delete { revision: None });
    unknown.target = ConnectorTargetInput::Origin {
        thread: "generic:copied-thread",
        message: "not-recorded",
    };
    assert!(
        fixture
            .store
            .change_connector_message(BOARD, &fixture.connector, unknown)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn generic_replies_use_confirmed_native_thread_identity() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native_copy().await?;
    let mut reply = fixture.post();
    reply.id = Some("reply-to-copy");
    reply.origin = Some(ConnectorOrigin {
        channel: Some("generic:room".into()),
        thread: "generic:copied-thread".into(),
        message: "reply/one".into(),
        subthread: None,
        context: None,
    });
    let reply = fixture
        .store
        .import_connector_reply(BOARD, &fixture.connector, &root, reply)
        .await?;
    assert_eq!(reply.thread_id, root);
    let state = fixture.store.thread_state(BOARD, &root).await?;
    assert_eq!(state.message_order.len(), 2);
    assert_eq!(state.root().unwrap().author, "manager");
    Ok(())
}

#[tokio::test]
async fn generic_new_imports_reject_detached_subthreads_without_breaking_retained_origin_decoding() -> anyhow::Result<()>
{
    let retained: board_domain::thread::ConnectorOrigin = serde_json::from_value(serde_json::json!({
        "channel":"generic:room", "thread":"generic:primary", "message":"existing-message", "subthread":"generic:detached", "context":null
    }))?;
    assert_eq!(retained.subthread(), Some("generic:detached"));
    for subthread in ["generic:detached", "generic:room:discussion-other"] {
        let fixture = Fixture::start().await?;
        let mut input = fixture.post();
        input.origin = Some(ConnectorOrigin {
            channel: Some("generic:room".into()),
            thread: "generic:room:discussion".into(),
            message: "message/one".into(),
            subthread: Some(subthread.into()),
            context: None,
        });
        assert!(
            fixture
                .store
                .import_connector_root(BOARD, &fixture.connector, input)
                .await
                .is_err(),
            "accepted detached subthread"
        );
    }
    for subthread in ["generic:room:discussion:nested", "generic:room:discussion:other"] {
        let fixture = Fixture::start().await?;
        let mut input = fixture.post();
        input.origin = Some(ConnectorOrigin {
            channel: Some("generic:room".into()),
            thread: "generic:room:discussion".into(),
            message: "message/one".into(),
            subthread: Some(subthread.into()),
            context: None,
        });
        let root = fixture
            .store
            .import_connector_root(BOARD, &fixture.connector, input)
            .await?;
        assert_eq!(
            fixture
                .store
                .thread_state(BOARD, &root.thread_id)
                .await?
                .root()
                .unwrap()
                .sync_import
                .as_ref()
                .unwrap()
                .origin
                .as_ref()
                .unwrap()
                .subthread(),
            Some(subthread)
        );
    }
    Ok(())
}

#[tokio::test]
async fn generic_new_import_subthread_is_a_strict_descendant_of_its_thread() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let mut input = fixture.post();
    input.origin = Some(ConnectorOrigin {
        channel: Some("generic:room".into()),
        thread: "generic:room:discussion".into(),
        message: "message/one".into(),
        subthread: Some("generic:room:discussion".into()),
        context: None,
    });
    assert!(
        fixture
            .store
            .import_connector_root(BOARD, &fixture.connector, input)
            .await
            .is_err(),
        "an equal thread is not a subthread"
    );
    Ok(())
}

#[tokio::test]
async fn generic_new_import_with_an_origin_requires_its_from_key() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let mut input = fixture.post();
    input.from = None;
    assert!(
        fixture
            .store
            .import_connector_root(BOARD, &fixture.connector, input)
            .await
            .is_err(),
        "a platform origin must name its source sync key"
    );
    Ok(())
}

#[tokio::test]
async fn generic_sync_can_react_label_and_link_native_messages_without_taking_edit_authorship() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let manager = caller(Principal::Person("manager".to_owned().try_into()?));
    let native = fixture
        .store
        .write_message(
            BOARD,
            &manager,
            "thr_01jd0000000000000000000010",
            None,
            board_domain::thread::ThreadAction::Post {
                channel: fixture.channel.as_str().into(),
                content: Content {
                    markdown: "Ordinary native root".into(),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        )
        .await?;
    let link = board_domain::thread::ConnectorLink {
        url: "https://example.invalid/provider".into(),
        message: None,
        snapshot: Default::default(),
        unavailable: None,
    };
    let mut outcomes = Vec::new();
    for (name, mutation) in [
        (
            "react",
            ConnectorMutationInput::React {
                emoji: "thumbsup".to_owned().try_into()?,
                change: ConnectorReaction::Add,
            },
        ),
        (
            "labels",
            ConnectorMutationInput::Labels {
                changes: BTreeMap::from([("provider".into(), Some("observed".into()))]),
                expected: Default::default(),
            },
        ),
        ("links", ConnectorMutationInput::Links { links: vec![link] }),
    ] {
        let mut input = change(mutation);
        input.from = None;
        input.target = ConnectorTargetInput::Message(&native.message_id);
        let result = fixture
            .store
            .change_connector_message(BOARD, &fixture.connector, input)
            .await;
        outcomes.push((
            name,
            result.is_ok_and(|message| message.as_deref() == Some(native.message_id.as_str())),
        ));
    }
    assert!(
        outcomes.iter().all(|(_, accepted)| *accepted),
        "native sync mutation results: {outcomes:?}"
    );
    let state = fixture.store.thread_state(BOARD, &native.thread_id).await?;
    assert_eq!(state.root().unwrap().author, "manager");
    assert_eq!(
        state.root().unwrap().labels.get("provider").map(String::as_str),
        Some("observed")
    );
    assert_eq!(state.root().unwrap().connector_links().len(), 1);
    for mutation in [
        ConnectorMutationInput::Edit {
            content: Content {
                markdown: "Cannot edit another author".into(),
                ..Default::default()
            },
            revision: None,
            mentioned: Default::default(),
        },
        ConnectorMutationInput::Delete { revision: None },
    ] {
        let mut input = change(mutation);
        input.from = None;
        input.target = ConnectorTargetInput::Message(&native.message_id);
        assert!(
            fixture
                .store
                .change_connector_message(BOARD, &fixture.connector, input)
                .await
                .is_err()
        );
    }
    fixture
        .store
        .mutate_board(
            BOARD,
            &manager,
            BoardAction::SetConnectorSync(ConnectorSyncGrant {
                channel: fixture.channel.clone(),
                workload_id: "connector".to_owned().try_into()?,
                key: KEY.into(),
                enabled: false,
            }),
        )
        .await?;
    let mut revoked = change(ConnectorMutationInput::Labels {
        changes: BTreeMap::from([("provider".into(), Some("revoked".into()))]),
        expected: Default::default(),
    });
    revoked.from = None;
    revoked.target = ConnectorTargetInput::Message(&native.message_id);
    assert!(
        fixture
            .store
            .change_connector_message(BOARD, &fixture.connector, revoked)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn generic_distinct_subthreads_may_reuse_external_message_ids_without_reclaiming_exact_locations()
-> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let mut reply = fixture.post();
    reply.id = Some("different-subthread-same-external-message");
    reply.origin = Some(ConnectorOrigin {
        channel: Some("generic:room".into()),
        thread: "generic:room:discussion".into(),
        message: "message/one".into(),
        subthread: Some("generic:room:discussion:other".into()),
        context: None,
    });
    let reply = fixture
        .store
        .import_connector_reply(BOARD, &fixture.connector, &root.thread_id, reply)
        .await?;
    assert_ne!(root.message_id, reply.message_id);
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "generic:room:discussion",
                Some("message/one")
            )
            .await?,
        Some((root.thread_id.clone(), reply.message_id.clone()))
    );
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "generic:room:discussion:other",
                Some("message/one")
            )
            .await?,
        Some((root.thread_id.clone(), reply.message_id.clone()))
    );
    let changed = fixture
        .store
        .change_connector_message(
            BOARD,
            &fixture.connector,
            change(ConnectorMutationInput::Edit {
                content: Content {
                    markdown: "Latest grouped subthread message".into(),
                    ..Default::default()
                },
                revision: None,
                mentioned: Default::default(),
            }),
        )
        .await?;
    assert_eq!(changed.as_deref(), Some(reply.message_id.as_str()));
    let state = fixture.store.thread_state(BOARD, &root.thread_id).await?;
    assert!(
        state
            .root()
            .unwrap()
            .content
            .as_ref()
            .unwrap()
            .markdown
            .starts_with("hello")
    );
    assert_eq!(
        state
            .message(&reply.message_id)
            .unwrap()
            .content
            .as_ref()
            .unwrap()
            .markdown,
        "Latest grouped subthread message"
    );
    let mut duplicate = fixture.post();
    duplicate.id = Some("same-exact-subthread-cannot-be-reclaimed");
    assert!(
        fixture
            .store
            .import_connector_reply(BOARD, &fixture.connector, &root.thread_id, duplicate)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn transfer_and_connector_import_compete_for_one_message_id() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let manager = caller(Principal::Person("manager".to_owned().try_into()?));
    let store = &fixture.store;
    let root = store
        .import_connector_root(BOARD, &fixture.connector, fixture.post())
        .await?;
    let source_board = "brd_01jd0000000000000000000009";
    store
        .mutate_board(source_board, &manager, BoardAction::Create { name: "Source".into() })
        .await?;
    let issue = store
        .create_issue(
            source_board,
            &manager,
            NewIssue {
                title: "Transfer".into(),
                channel: fixture.channel.clone(),
                body: String::new(),
                status: IssueStatus::Todo,
                labels: Default::default(),
                assignees: Default::default(),
                fields: Default::default(),
                issue_type: None,
                milestone: None,
                tenant: Default::default(),
            },
            None,
        )
        .await?;
    let mut input = fixture.post();
    input.id = Some("reply-race");
    input.origin.as_mut().unwrap().message = "reply-race".into();
    input.origin.as_mut().unwrap().subthread = None;
    let (ids, mut pinned) = tokio::sync::mpsc::channel(1);
    let barrier = Arc::new(Barrier::new(2));
    let transfer = async {
        let id = pinned.recv().await.context("connector binding missing")?;
        store
            .write_message(
                source_board,
                &manager,
                &issue.thread_id,
                None,
                ThreadAction::Reply {
                    no_sync: None,
                    reply_to: None,
                    id,
                    after: None,
                    content: Content {
                        markdown: "moving reply".into(),
                        ..Default::default()
                    },
                    labels: Default::default(),
                },
            )
            .await?;
        barrier.wait().await;
        store
            .transfer_issue(
                source_board,
                &BothBoards(manager.clone()),
                &issue.id,
                BOARD,
                None,
                "transfer-race",
            )
            .await
    };
    let connector = BOUND_REPLY.scope(
        (ids, barrier.clone()),
        store.import_connector_reply(BOARD, &fixture.connector, &root.thread_id, input),
    );
    let (moved, imported) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(transfer, connector)
    })
    .await?;
    match (moved, imported) {
        (Ok(_), Err(error)) => assert!(
            error
                .chain()
                .any(|cause| cause.downcast_ref::<ThreadError>() == Some(&ThreadError::MessageExists)),
            "{error:#}"
        ),
        (Err(error), Ok(_)) => assert!(
            matches!(
                error.downcast_ref::<TransferError>(),
                Some(TransferError::MessageConflict)
            ),
            "{error:#}"
        ),
        _ => anyhow::bail!("connector and transfer must have exactly one winner"),
    }
    Ok(())
}

struct BothBoards(Caller);

impl BoardCallers for BothBoards {
    async fn caller(&self, _: &str) -> anyhow::Result<Option<Caller>> {
        Ok(Some(self.0.clone()))
    }
}

fn slack_file() -> Attachment {
    Attachment {
        id: format!("att_{}", uuid::Uuid::from_u128(1)),
        name: "report.pdf".to_owned(),
        content_type: "application/pdf".to_owned(),
        size: 2048,
        source: Some(Source::Provider(Box::new(ProviderSource {
            r#ref: ProviderFileRef {
                kind: Some(Kind::SlackFile(Box::new(SlackFileRef {
                    team_id: "T0123".to_owned(),
                    file_id: "F0123".to_owned(),
                    provider_revision: None,
                }))),
            }
            .into(),
            location: ProviderLocation {
                download_url: "https://files.example.com/report.pdf".to_owned(),
            }
            .into(),
            connection: Default::default(),
            declared: DeclaredFile {
                file_name: "report.pdf".to_owned(),
                media_type: Some("application/pdf".to_owned()),
                declared_size: Some(2048),
            }
            .into(),
            ..Default::default()
        }))),
        availability: Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn transfer_keeps_a_provider_attachment_as_a_reference_without_copying_bytes() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let manager = caller(Principal::Person("manager".to_owned().try_into()?));
    let store = &fixture.store;
    let destination_board = "brd_01jd0000000000000000000010";
    store
        .mutate_board(
            destination_board,
            &manager,
            BoardAction::Create {
                name: "Destination".into(),
            },
        )
        .await?;
    let issue = store
        .create_issue(
            BOARD,
            &manager,
            NewIssue {
                title: "Transfer".into(),
                channel: fixture.channel.clone(),
                body: String::new(),
                status: IssueStatus::Todo,
                labels: Default::default(),
                assignees: Default::default(),
                fields: Default::default(),
                issue_type: None,
                milestone: None,
                tenant: Default::default(),
            },
            None,
        )
        .await?;
    let mut input = fixture.post();
    input.id = Some("reply-with-file");
    input.origin = None;
    let file = slack_file();
    store
        .import_connector_reply_with_command_id(
            BOARD,
            &fixture.connector,
            &issue.thread_id,
            input,
            vec![file.clone()],
            CommandId::new(Uuid::from_u128(1)),
        )
        .await?;

    store
        .transfer_issue(
            BOARD,
            &BothBoards(manager.clone()),
            &issue.id,
            destination_board,
            None,
            "transfer-provider-file",
        )
        .await?;

    let thread = store.read_thread(destination_board, &manager, &issue.thread_id).await?;
    let attachments: Vec<_> = thread
        .messages()
        .filter_map(|message| message.content.as_option())
        .flat_map(|content| content.attachments.iter().cloned())
        .collect();
    assert_eq!(attachments, vec![file]);
    Ok(())
}
