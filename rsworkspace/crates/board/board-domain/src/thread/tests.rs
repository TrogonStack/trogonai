use super::*;
use trogon_decider::{EventData, EventDecode, EventEncode, EventType};
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode};

fn content(markdown: &str) -> Content {
    Content {
        markdown: markdown.into(),
        ..Default::default()
    }
}
fn command(action: ThreadAction) -> ThreadCommand {
    ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: "thr_1".into(),
        actor: "ada".into(),
        idempotency_key: None,
        action,
    }
}
fn post() -> ThreadCommand {
    command(ThreadAction::Post {
        channel: "dev/tools".into(),
        content: content("@ada root"),
        labels: Labels::from([("team".into(), "core".into())]),
    })
}

fn write(command: &ThreadCommand) -> ThreadWrite<'_> {
    ThreadWrite::new(command, true).unwrap()
}

#[test]
fn thread_writes_require_valid_inputs_after_deserialization() {
    for (command, field) in [
        (
            ThreadCommand {
                actor: " ".into(),
                ..post()
            },
            "actor",
        ),
        (
            ThreadCommand {
                thread_id: String::new(),
                ..post()
            },
            "thread id",
        ),
        (
            ThreadCommand {
                idempotency_key: Some(" ".into()),
                ..post()
            },
            "idempotency key",
        ),
        (reply("", "thr_1"), "message id"),
        (
            command(ThreadAction::Labels {
                id: "thr_1".into(),
                changes: vec![],
            }),
            "empty label changes",
        ),
    ] {
        let wire = serde_json::to_vec(&command).unwrap();
        let decoded: ThreadCommand = serde_json::from_slice(&wire).unwrap();
        assert_eq!(
            ThreadWrite::new(&decoded, false).err(),
            Some(ThreadError::Invalid(field))
        );
    }
}

#[test]
fn thread_write_borrows_the_command_and_reuses_the_recorded_fingerprint() {
    let mut command = post();
    command.idempotency_key = Some("request".into());
    let write = ThreadWrite::new(&command, false).unwrap();
    assert!(std::ptr::eq(write.command(), &command));
    assert_eq!(write.stream_id(), command.thread_id);
    let (state, events) = trogon_decider_testing::evaluate_decision(ThreadState::default(), &write).unwrap();
    assert_eq!(
        events.as_slice()[0].receipt.fingerprint.as_slice(),
        command.fingerprint().unwrap()
    );
    assert!(matches!(state.decide(&write), Err(ThreadError::AlreadyApplied { .. })));
}

#[test]
fn thread_write_checks_a_nested_edit_before_loading_the_thread() {
    let mut change = connector_change(None);
    let ThreadAction::ImportConnectorChange { action, .. } = &mut change.action else {
        unreachable!()
    };
    **action = ThreadAction::EditTaskRoot {
        id: "other".into(),
        if_revision: 1,
        content: content("update"),
    };
    assert_eq!(
        ThreadWrite::new(&change, false).err(),
        Some(ThreadError::Invalid("task root"))
    );
}

#[test]
fn thread_history_without_actor_kind_still_decodes_and_replays() {
    let initial = ThreadState::default();
    let mut event = initial.decide(&write(&post())).unwrap().remove(0);
    event.actor_is_workload = None;
    let bytes = EventEncode::encode(&event).unwrap();
    let kind = event.event_type().unwrap();
    let decoded = ThreadEvent::decode(EventData::new(kind, &bytes)).unwrap().unwrap();
    assert_eq!(decoded.actor_is_workload, None);
    let replayed = initial.evolve(&decoded).unwrap();
    assert_eq!(replayed.root().unwrap().author, "ada");
}

fn execute(state: &mut ThreadState, cmd: &ThreadCommand) -> Result<Vec<ThreadEvent>, ThreadError> {
    let events = state.decide(&ThreadWrite::new(cmd, true)?)?;
    for event in &events {
        *state = std::mem::take(state).evolve(event)?;
    }
    Ok(events)
}
fn reply(id: &str, after: &str) -> ThreadCommand {
    command(ThreadAction::Reply {
        no_sync: None,
        reply_to: None,
        id: id.into(),
        after: Some(after.into()),
        content: content("a reply"),
        labels: Labels::new(),
    })
}

fn connector_metadata(origin: Option<ConnectorOrigin>) -> ConnectorImportMetadata {
    ConnectorImportMetadata {
        key: ConnectorKey {
            value: "generic".into(),
        }
        .into(),
        from: Default::default(),
        origin: origin.map_or_else(Default::default, Into::into),
        author: ConnectorActor::default().into(),
        mentioned: Default::default(),
        links: Vec::new(),
    }
}

fn connector_root(origin: Option<ConnectorOrigin>) -> ThreadCommand {
    let mut command = command(ThreadAction::ImportConnectorRoot {
        channel: "dev/tools".into(),
        content: content("external root"),
        labels: Labels::new(),
        metadata: connector_metadata(origin),
        no_sync: false,
    });
    command.actor = "connector+generic:user:alice".into();
    command.actor_is_workload = true;
    command
}

fn connector_change(source_context: Option<String>) -> ThreadCommand {
    let mut command = command(ThreadAction::ImportConnectorChange {
        channel: "dev/tools".parse().unwrap(),
        action: Box::new(ThreadAction::Edit {
            id: "thr_1".into(),
            if_revision: None,
            content: content("edited externally"),
        }),
        from: Some(ConnectorKey {
            value: "generic".into(),
        }),
        author: ConnectorActor::default(),
        mentioned: BTreeMap::new(),
        source_context,
    });
    command.actor = "connector+generic:system".into();
    command.actor_is_workload = true;
    command
}

fn imported_origin() -> ConnectorOrigin {
    ConnectorOrigin {
        channel: Some("generic:room".into()),
        thread: "generic:room:discussion".into(),
        message: "message/one".into(),
        subthread: None,
        context: Some("provider-version-1".into()),
    }
}

#[test]
fn connector_source_context_persists_and_requires_an_origin() {
    let mut state = ThreadState::default();
    execute(&mut state, &connector_root(Some(imported_origin()))).unwrap();

    let events = state
        .decide(&write(&connector_change(Some("provider-version-2".into()))))
        .unwrap();
    assert_eq!(
        events[0]
            .message
            .as_option()
            .and_then(|message| message.sync_import.as_option())
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.context.as_deref()),
        Some("provider-version-2")
    );
    for event in &events {
        state = std::mem::take(&mut state).evolve(event).unwrap();
    }
    assert_eq!(
        state
            .root()
            .and_then(|message| message.sync_import.as_option())
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.context.as_deref()),
        Some("provider-version-2")
    );

    let events = state.decide(&write(&connector_change(None))).unwrap();
    for event in &events {
        state = std::mem::take(&mut state).evolve(event).unwrap();
    }
    assert_eq!(
        state
            .root()
            .and_then(|message| message.sync_import.as_option())
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.context.as_deref()),
        Some("provider-version-2")
    );

    for invalid in [String::new(), "a".repeat(301), "bad\0context".into()] {
        assert_eq!(
            ThreadWrite::new(&connector_change(Some(invalid)), true).err(),
            Some(ThreadError::Invalid("connector source context"))
        );
    }

    let mut without_origin = ThreadState::default();
    execute(&mut without_origin, &connector_root(None)).unwrap();
    assert_eq!(
        without_origin.decide(&write(&connector_change(Some("provider-version-2".into())))),
        Err(ThreadError::Invalid("connector source context"))
    );
}

#[test]
fn mentions_are_distinct_and_email_addresses_are_excluded() {
    assert_eq!(
        mentioned_handles("Ping @ada, @build-bot and @ada. Email x@example.com."),
        BTreeSet::from(["ada".into(), "build-bot".into()])
    );
}

#[test]
fn reply_guards_use_the_latest_message_and_replies_inherit_root_labels() {
    let mut state = ThreadState::default();
    execute(&mut state, &post()).unwrap();
    let posted = execute(&mut state, &reply("msg_2", "thr_1")).unwrap();
    assert_eq!(
        posted[0].effective_labels().get("team").map(String::as_str),
        Some("core")
    );
    assert_eq!(
        state.decide(&write(&reply("msg_3", "thr_1"))),
        Err(ThreadError::ReplyConflict)
    );
    execute(&mut state, &reply("msg_3", "msg_2")).unwrap();
    assert_eq!(state.message_order, ["thr_1", "msg_2", "msg_3"]);
}

#[test]
fn edit_and_atomic_label_guards_reject_stale_writers() {
    let mut state = ThreadState::default();
    execute(&mut state, &post()).unwrap();
    let edit = command(ThreadAction::Edit {
        id: "thr_1".into(),
        if_revision: Some(1),
        content: content("ping @bill"),
    });
    execute(&mut state, &edit).unwrap();
    assert_eq!(state.decide(&write(&edit)), Err(ThreadError::RevisionConflict));
    assert_eq!(
        state
            .root()
            .and_then(|root| root.mentions.as_option())
            .map(|mentions| mentions.values.clone()),
        Some(vec!["bill".into()])
    );
    let changes = vec![
        LabelChange {
            key: "owner".into(),
            condition: LabelCondition::Absent,
            value: Some("bill".into()),
        },
        LabelChange {
            key: "team".into(),
            condition: LabelCondition::Equal("platform".into()),
            value: None,
        },
    ];
    assert_eq!(
        state.decide(&write(&command(ThreadAction::Labels {
            id: "thr_1".into(),
            changes
        }))),
        Err(ThreadError::LabelConflict("team".into()))
    );
    assert!(!state.root().unwrap().labels.contains_key("owner"));
    let system_label = LabelChange {
        key: "board.task".into(),
        condition: LabelCondition::Any,
        value: Some("claimed".into()),
    };
    assert_eq!(
        ThreadWrite::new(
            &command(ThreadAction::Labels {
                id: "thr_1".into(),
                changes: vec![system_label]
            }),
            true
        )
        .err(),
        Some(ThreadError::Invalid("label key"))
    );
}

#[test]
fn dependency_reaction_reports_deleted_when_the_task_root_was_tombstoned() {
    let mut state = ThreadState::default();
    execute(
        &mut state,
        &command(ThreadAction::CreateTask {
            assignee: None,
            channel: "dev".into(),
            content: content("Follow-up task"),
            labels: Labels::new(),
            needs: BTreeSet::from(["required-task".into()]),
        }),
    )
    .unwrap();
    execute(
        &mut state,
        &command(ThreadAction::Delete {
            id: "thr_1".into(),
            if_revision: None,
        }),
    )
    .unwrap();
    let reactor = command(ThreadAction::Task {
        command: TaskCommand::DependencyChanged {
            observed_position: 0,
            dependency: "required-task".into(),
            completed: true,
        },
        now_ms: 0,
    });
    assert_eq!(state.decide(&write(&reactor)), Err(ThreadError::Deleted));
}

#[test]
fn retry_receipt_survives_replay_and_delete_without_retaining_the_content() {
    let mut state = ThreadState::default();
    let mut create = post();
    create.idempotency_key = Some("request-1".into());
    let original = execute(&mut state, &create).unwrap().remove(0);
    let old_reply = execute(&mut state, &reply("msg_2", "thr_1")).unwrap().remove(0);
    execute(
        &mut state,
        &command(ThreadAction::Delete {
            id: "thr_1".into(),
            if_revision: Some(1),
        }),
    )
    .unwrap();
    let visible = state.visible_event(&original).unwrap();
    assert!(visible.message.is_deleted());
    assert!(
        visible
            .message
            .as_option()
            .and_then(|message| message.mentions.as_option())
            .is_none_or(StringSet::is_empty)
            && visible.effective_labels().is_empty()
            && !visible.receipt.is_set()
    );
    assert!(state.visible_event(&old_reply).unwrap().effective_labels().is_empty());
    let snapshot = <state_v1::ThreadStateSnapshot as SnapshotPayloadEncode>::encode(state.as_ref()).unwrap();
    assert!(!snapshot.windows(9).any(|window| window == b"@ada root"));
    let restored = ThreadState::try_from(
        <state_v1::ThreadStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&snapshot)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        restored.decide(&write(&create)),
        Err(ThreadError::AlreadyApplied {
            message_id: "thr_1".into(),
            revision: 1
        })
    );
    create.action = ThreadAction::Delete {
        id: "msg_2".into(),
        if_revision: None,
    };
    assert_eq!(restored.decide(&write(&create)), Err(ThreadError::KeyConflict));
}

#[test]
fn task_transitions_update_root_revision_labels_and_keep_actor_scoped_receipts() {
    let mut state = ThreadState::default();
    let create = command(ThreadAction::CreateTask {
        assignee: None,
        channel: "dev".into(),
        content: content("build"),
        labels: Labels::new(),
        needs: BTreeSet::new(),
    });
    execute(&mut state, &create).unwrap();
    assert_eq!(
        state
            .root()
            .and_then(|root| root.labels.as_option())
            .and_then(|labels| labels.get("board.task"))
            .map(String::as_str),
        Some("ready")
    );
    let stale = command(ThreadAction::ClaimReady {
        if_revision: 0,
        lease_ms: 100,
        now_ms: 25,
    });
    assert_eq!(state.decide(&write(&stale)), Err(ThreadError::RevisionConflict));
    let mut cmd = command(ThreadAction::Task {
        command: TaskCommand::Claim { lease_ms: 100 },
        now_ms: 25,
    });
    cmd.idempotency_key = Some("claim".into());
    let events = execute(&mut state, &cmd).unwrap();
    assert_eq!(events.last().unwrap().change.kind(), "task.claimed");
    assert_eq!(
        state
            .root()
            .and_then(|root| root.labels.as_option())
            .and_then(|labels| labels.get("board.task"))
            .map(String::as_str),
        Some("claimed")
    );
    cmd.action = ThreadAction::Task {
        command: TaskCommand::Claim { lease_ms: 100 },
        now_ms: 50,
    };
    assert_eq!(
        state.decide(&write(&cmd)),
        Err(ThreadError::AlreadyApplied {
            message_id: "thr_1".into(),
            revision: 2
        })
    );
}

#[test]
fn needs_retry_ignores_server_derived_completion_set() {
    let mut state = ThreadState::default();
    execute(
        &mut state,
        &command(ThreadAction::CreateTask {
            assignee: None,
            channel: "dev".into(),
            content: content("work"),
            labels: Labels::new(),
            needs: BTreeSet::new(),
        }),
    )
    .unwrap();
    let needs = BTreeSet::from(["thr_prerequisite".to_owned()]);
    let mut update = command(ThreadAction::Task {
        command: TaskCommand::SetNeeds {
            needs: needs.clone(),
            completed: BTreeSet::new(),
        },
        now_ms: 10,
    });
    update.idempotency_key = Some("needs".into());
    let persisted = execute(&mut state, &update).unwrap();
    update.action = ThreadAction::Task {
        command: TaskCommand::SetNeeds {
            needs: needs.clone(),
            completed: needs,
        },
        now_ms: 20,
    };
    assert_eq!(
        state.decide(&write(&update)),
        Err(ThreadError::AlreadyApplied {
            message_id: "thr_1".into(),
            revision: persisted.last().unwrap().message.revision
        })
    );
}

#[test]
fn codec_distinguishes_foreign_events_from_corrupt_thread_events() {
    let event = ThreadState::default().decide(&write(&post())).unwrap().remove(0);
    let bytes = EventEncode::encode(&event).unwrap();
    let kind = event.event_type().unwrap();
    assert_eq!(ThreadEvent::decode(EventData::new(kind, &bytes)).unwrap(), Some(event));
    assert_eq!(ThreadEvent::decode(EventData::new("grant.added", &[])).unwrap(), None);
    assert!(ThreadEvent::decode(EventData::new(kind, &[])).is_err());
    let mut state = ThreadState::default();
    let posted = state.decide(&write(&post())).unwrap().remove(0);
    state = state.evolve(&posted).unwrap();
    let deleted = state
        .decide(&write(&command(ThreadAction::Delete {
            id: "thr_1".into(),
            if_revision: None,
        })))
        .unwrap()
        .remove(0);
    let wrong_type = deleted.event_type().unwrap();
    assert!(ThreadEvent::decode(EventData::new(wrong_type, &bytes)).is_err());
}

#[test]
fn connector_receipt_replay_rejects_forged_identity_and_content_mutation() {
    let mut state = ThreadState::default();
    execute(&mut state, &post()).unwrap();
    let mut cmd = command(ThreadAction::RecordConnectorDelivery {
        message: "thr_1".into(),
        delivery: ConnectorDelivery {
            owner: trogonai_board_proto::v1::PrincipalId {
                value: "connector".into(),
            }
            .into(),
            target: ConnectorTarget {
                value: "delivery:destination".into(),
            }
            .into(),
            action: Some(ConnectorDeliveryActionCase::Thread(Box::new(
                v1::ConnectorThreadDelivery {
                    target_kind: ConnectorTargetKind::Channel.into(),
                    cause: ConnectorSyncCause::Config.into(),
                },
            ))),
        },
    });
    cmd.actor = "connector".into();
    cmd.actor_is_workload = true;
    let event = state.decide(&write(&cmd)).unwrap().remove(0);
    assert!(state.clone().evolve(&event).is_ok());
    let mut wrong_actor = event.clone();
    wrong_actor.actor = "another-connector".into();
    let mut wrong_kind = event.clone();
    wrong_kind.actor_is_workload = Some(false);
    let mut missing_kind = event.clone();
    missing_kind.actor_is_workload = None;
    let mut mutated_message = event.clone();
    let forged = mutated_message.message.as_option_mut().unwrap();
    forged.revision += 1;
    forged.content = Some(content("forged content")).into();
    for forged in [wrong_actor, wrong_kind, missing_kind, mutated_message] {
        assert!(
            state.clone().evolve(&forged).is_err(),
            "connector bookkeeping must preserve its authenticated owner and original message"
        );
    }
}

#[test]
fn delivered_copy_reads_a_recorded_slack_copy_from_any_connector_owner() {
    let mut state = ThreadState::default();
    execute(&mut state, &post()).unwrap();
    let target = "slack-support:C0123ABC:1730000000.000001";
    let mut cmd = command(ThreadAction::RecordConnectorDelivery {
        message: "thr_1".into(),
        delivery: ConnectorDelivery {
            owner: trogonai_board_proto::v1::PrincipalId {
                value: "connector".into(),
            }
            .into(),
            target: ConnectorTarget { value: target.into() }.into(),
            action: Some(ConnectorDeliveryActionCase::Message(Box::new(
                v1::ConnectorMessageDelivery {
                    external: ConnectorCopy {
                        thread: ConnectorTarget { value: target.into() }.into(),
                        message: "1730000000.000002".into(),
                    }
                    .into(),
                    files: ConnectorFiles {
                        status: v1::connector_files::Status::Unspecified.into(),
                        ids: Vec::new(),
                    }
                    .into(),
                },
            ))),
        },
    });
    cmd.actor = "connector".into();
    cmd.actor_is_workload = true;
    assert_eq!(state.connector_delivery().delivered_copy("thr_1", target), None);
    execute(&mut state, &cmd).unwrap();
    let copy = state
        .connector_delivery()
        .delivered_copy("thr_1", target)
        .expect("the receipt is decider state");
    assert_eq!(copy.thread().value, target);
    assert_eq!(copy.message(), "1730000000.000002");
    assert_eq!(
        state
            .connector_delivery()
            .delivered_copy("thr_1", "slack-support:C0123ABC:1730000000.000009"),
        None
    );
    assert_eq!(state.connector_delivery().delivered_copy("msg_other", target), None);
}

#[test]
fn closing_a_claim_attempt_preserves_a_receiver_receipt_that_rejects_a_delayed_grant() {
    let mut state = ThreadState::default();
    execute(
        &mut state,
        &command(ThreadAction::CreateTask {
            assignee: None,
            channel: "dev".into(),
            content: content("build"),
            labels: Labels::new(),
            needs: BTreeSet::new(),
        }),
    )
    .unwrap();
    let revision = state.root().unwrap().revision;
    let key = "board.claim-next.test";
    let mut close = command(ThreadAction::CloseClaimAttempt {
        request: key.into(),
        attempt: 1,
        if_revision: revision,
    });
    close.idempotency_key = Some(key.into());
    execute(&mut state, &close).unwrap();
    assert!(matches!(
        state.decide(&write(&close)),
        Err(ThreadError::AlreadyApplied { .. })
    ));
    let grant = ThreadCommand {
        action: ThreadAction::ClaimReady {
            if_revision: revision,
            lease_ms: 200,
            now_ms: 10,
        },
        ..close
    };
    assert_eq!(state.decide(&write(&grant)), Err(ThreadError::KeyConflict));
}

#[test]
fn redundant_observation_on_completed_dependent_preserves_revision_and_completion() {
    let mut state = ThreadState::default();
    execute(
        &mut state,
        &command(ThreadAction::CreateTask {
            channel: "dev".into(),
            content: content("dependent"),
            needs: BTreeSet::from(["need".into()]),
            assignee: None,
            labels: Labels::new(),
        }),
    )
    .unwrap();
    let observe = |pos| TaskCommand::DependencyChanged {
        dependency: "need".into(),
        completed: true,
        observed_position: pos,
    };
    let action = |c| command(ThreadAction::Task { command: c, now_ms: 1 });
    for c in [
        observe(1),
        TaskCommand::Claim { lease_ms: 100 },
        TaskCommand::Complete { epoch: 1 },
    ] {
        execute(&mut state, &action(c)).unwrap();
    }
    let before = state.clone();
    assert!(state.task().unwrap().completion.is_set());
    let result = execute(&mut state, &action(observe(2)));
    assert!(matches!(result, Err(ThreadError::NoChange)) || result.unwrap().is_empty());
    assert_eq!(before, state);
}

#[test]
fn fence_preserves_an_applied_receipt() {
    let mut state = ThreadState::default();
    let mut create = post();
    create.idempotency_key = Some("before-fence".into());
    execute(&mut state, &create).unwrap();
    state = state.evolve(&transfer_fence()).unwrap();
    assert_eq!(
        state.decide(&write(&create)),
        Err(ThreadError::AlreadyApplied {
            message_id: "thr_1".into(),
            revision: 1
        })
    );
    assert_eq!(
        state.decide(&write(&reply("msg_2", "thr_1"))),
        Err(ThreadError::TransferFenced)
    );
}

fn connector_link(url: &str) -> ConnectorLink {
    ConnectorLink {
        url: url.into(),
        message: None,
        snapshot: Default::default(),
        unavailable: None,
    }
}

fn connector_links_change(links: Vec<ConnectorLink>, source_context: Option<String>) -> ThreadCommand {
    let mut command = command(ThreadAction::ImportConnectorChange {
        channel: "dev/tools".parse().unwrap(),
        action: Box::new(ThreadAction::ConnectorLinks {
            id: "thr_1".into(),
            links,
        }),
        from: Some(ConnectorKey {
            value: "generic".into(),
        }),
        author: ConnectorActor::default(),
        mentioned: BTreeMap::new(),
        source_context,
    });
    command.actor = "connector+generic:system".into();
    command.actor_is_workload = true;
    command
}

fn origin_context(state: &ThreadState) -> Option<&str> {
    state
        .root()?
        .sync_import
        .as_option()?
        .origin
        .as_option()?
        .context
        .as_deref()
}

fn event_origin_mut(event: &mut ThreadEvent) -> &mut ConnectorOrigin {
    event
        .message
        .as_option_mut()
        .unwrap()
        .sync_import
        .as_option_mut()
        .unwrap()
        .origin
        .as_option_mut()
        .unwrap()
}

#[test]
fn linked_change_accepts_a_context_only_origin_update() {
    let mut state = ThreadState::default();
    execute(&mut state, &connector_root(Some(imported_origin()))).unwrap();
    let link = connector_link("https://example.invalid/thread");
    for context in ["provider-version-2", "provider-version-3"] {
        let events = state
            .decide(&write(&connector_links_change(
                vec![link.clone()],
                Some(context.into()),
            )))
            .unwrap();
        for event in &events {
            state = std::mem::take(&mut state).evolve(event).unwrap();
        }
        assert_eq!(state.root().unwrap().connector_links().len(), 1);
        assert_eq!(state.root().unwrap().connector_links()[0], link);
        assert_eq!(origin_context(&state), Some(context));
    }
}

#[test]
fn linked_change_rejects_other_origin_field_changes() {
    let mut state = ThreadState::default();
    execute(&mut state, &connector_root(Some(imported_origin()))).unwrap();
    let link = connector_link("https://example.invalid/thread");
    let events = state
        .decide(&write(&connector_links_change(
            vec![link.clone()],
            Some("provider-version-2".into()),
        )))
        .unwrap();
    for event in &events {
        state = std::mem::take(&mut state).evolve(event).unwrap();
    }
    let event = state
        .decide(&write(&connector_links_change(
            vec![link],
            Some("provider-version-3".into()),
        )))
        .unwrap()
        .remove(0);

    let mut changed = event.clone();
    event_origin_mut(&mut changed).channel = Some("generic:other".into());
    assert_eq!(state.clone().evolve(&changed), Err(ThreadError::RevisionConflict));

    let mut changed = event.clone();
    event_origin_mut(&mut changed).thread = "generic:room:other".into();
    assert_eq!(state.clone().evolve(&changed), Err(ThreadError::RevisionConflict));

    let mut changed = event.clone();
    event_origin_mut(&mut changed).message = "message/two".into();
    assert_eq!(state.clone().evolve(&changed), Err(ThreadError::RevisionConflict));

    let mut changed = event;
    event_origin_mut(&mut changed).subthread = Some("other".into());
    assert_eq!(state.evolve(&changed), Err(ThreadError::RevisionConflict));
}

#[test]
fn linked_change_rejects_an_origin_appearing_or_disappearing() {
    let link = connector_link("https://example.invalid/thread");

    let mut without = ThreadState::default();
    execute(&mut without, &connector_root(None)).unwrap();
    let mut appeared = without
        .decide(&write(&connector_links_change(Vec::new(), None)))
        .unwrap()
        .remove(0);
    let metadata = appeared
        .message
        .as_option_mut()
        .unwrap()
        .sync_import
        .as_option_mut()
        .unwrap();
    metadata.origin = Some(ConnectorOrigin {
        context: Some("provider-version-2".into()),
        ..imported_origin()
    })
    .into();
    assert_eq!(without.evolve(&appeared), Err(ThreadError::RevisionConflict));

    let mut with = ThreadState::default();
    execute(&mut with, &connector_root(Some(imported_origin()))).unwrap();
    let events = with
        .decide(&write(&connector_links_change(
            vec![link.clone()],
            Some("provider-version-2".into()),
        )))
        .unwrap();
    for event in &events {
        with = std::mem::take(&mut with).evolve(event).unwrap();
    }
    let mut disappeared = with
        .decide(&write(&connector_links_change(
            vec![link],
            Some("provider-version-3".into()),
        )))
        .unwrap()
        .remove(0);
    disappeared
        .message
        .as_option_mut()
        .unwrap()
        .sync_import
        .as_option_mut()
        .unwrap()
        .origin = Default::default();
    assert_eq!(with.evolve(&disappeared), Err(ThreadError::RevisionConflict));
}

#[test]
fn visible_event_hides_where_attachment_bytes_live() {
    let mut state = ThreadState::default();
    let mut create = post();
    let ThreadAction::Post { content, .. } = &mut create.action else {
        unreachable!()
    };
    content.attachments = vec![Attachment {
        id: "att_1".into(),
        name: "notes.txt".into(),
        content_type: "text/plain".into(),
        size: 5,
        source: Some(Source::Provider(Box::default())),
        availability: Some(v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into()),
        ..Default::default()
    }];
    execute(&mut state, &create).unwrap();
    let linked = execute(
        &mut state,
        &command(ThreadAction::LinkAttachmentFile {
            message: "thr_1".into(),
            attachment: "att_1".into(),
            file_import_id: "import".into(),
            attempt: 1,
            claim_check: AttachmentClaimCheck(ClaimCheck {
                storage_ref: trogonai_identity_proto::trogonai::files::types::v1alpha1::StorageLocator {
                    value: "secret-object".into(),
                }
                .into(),
                ..Default::default()
            }),
        }),
    )
    .unwrap()
    .remove(0);

    let visible = state.visible_event(&linked).unwrap();
    let Some(ThreadChangeCase::AttachmentLinked(change)) = &visible.change.change else {
        panic!("expected a linked attachment");
    };
    assert_eq!(change.attachment, "att_1");
    assert!(change.file_import_id.is_empty() && change.claim_check.is_unset());
    let attachment = &visible.message.content.attachments[0];
    assert_eq!((attachment.name.as_str(), attachment.size), ("notes.txt", 5));
    assert!(attachment.source.is_none() && attachment.uploader.is_unset());
}

fn transfer_fence() -> ThreadEvent {
    ThreadEvent {
        change: ThreadChange {
            change: Some(
                v1::TransferFenceAcquired {
                    transfer_id: "transfer".into(),
                }
                .into(),
            ),
        }
        .into(),
        ..Default::default()
    }
}

#[test]
fn root_reservation_and_initial_claim_agree_on_dependencies_owner_and_deadline() {
    use crate::task::{ClaimTokenHash, VercelInitialClaim};
    let token_hash = ClaimTokenHash::from_secret("test");
    let request = |ready: bool, assignee: &str, lease_ms: u64| {
        command(ThreadAction::StartVercelTask {
            root: Some(VercelTaskRoot {
                channel: "dev/tools".into(),
                content: content("task"),
                labels: Labels::new(),
                no_sync: false,
            }),
            start: VercelTaskStart {
                needs: BTreeSet::from(["dependency".into()]),
                completed: if ready {
                    BTreeSet::from(["dependency".into()])
                } else {
                    BTreeSet::new()
                },
                assignee: Some(assignee.into()),
                claim: Some(VercelInitialClaim {
                    token_hash: token_hash.clone(),
                    now_ms: 5,
                    lease_ms,
                }),
            },
        })
    };
    let mut state = ThreadState::default();
    for (cmd, expected) in [
        (request(false, "ada", 10), TaskError::ClaimWaiting),
        (request(true, "grace", 10), TaskError::ClaimAssigned),
        (request(true, "ada", u64::MAX), TaskError::InvalidDuration),
    ] {
        assert!(!state.can_reserve_root(&write(&cmd)));
        assert_eq!(state.decide(&write(&cmd)), Err(ThreadError::Task(expected)));
    }
    let cmd = request(true, "ada", 10);
    assert!(state.can_reserve_root(&write(&cmd)));
    let events = execute(&mut state, &cmd).unwrap();
    assert_eq!(events.len(), 4);
    let lease = state.task().unwrap().vercel_claim(&token_hash, 6).unwrap();
    assert_eq!(
        (lease.holder.as_str(), lease.epoch, lease.expires_at_ms),
        ("ada", 1, 15)
    );
    assert!(!state.can_reserve_root(&write(&cmd)));
}

#[test]
fn empty_and_fenced_threads_need_no_root_until_creation() {
    let mut empty = ThreadState::try_from(state_v1::ThreadStateSnapshot::default()).unwrap();
    assert_eq!(
        empty.decide(&write(&reply("msg_2", "thr_1"))),
        Err(ThreadError::NoThread)
    );
    let fenced = empty.clone().evolve(&transfer_fence()).unwrap();
    let restored = ThreadState::try_from(state_v1::ThreadStateSnapshot::from(fenced)).unwrap();
    assert!(!restored.can_reserve_root(&write(&post())));
    assert_eq!(restored.decide(&write(&post())), Err(ThreadError::TransferFenced));

    execute(&mut empty, &post()).unwrap();
    let restored = ThreadState::try_from(state_v1::ThreadStateSnapshot::from(empty)).unwrap();
    let missing = command(ThreadAction::Delete {
        id: "missing".into(),
        if_revision: None,
    });
    assert_eq!(restored.decide(&write(&missing)), Err(ThreadError::NoMessage));
}

#[test]
fn restore_rejects_inconsistent_message_and_receipt_indexes() {
    let mut state = ThreadState::default();
    let mut create = post();
    create.idempotency_key = Some("request".into());
    execute(&mut state, &create).unwrap();
    execute(&mut state, &reply("msg_2", "thr_1")).unwrap();
    let snapshot = state_v1::ThreadStateSnapshot::from(state);
    let mut missing_root = snapshot.clone();
    missing_root.messages.remove(0);
    assert!(ThreadState::try_from(missing_root).is_err());
    let mut wrong_id = snapshot.clone();
    wrong_id.messages[0].id = "another".into();
    assert!(ThreadState::try_from(wrong_id).is_err());
    let mut duplicate = snapshot.clone();
    duplicate.message_order[1] = "thr_1".into();
    assert!(ThreadState::try_from(duplicate).is_err());
    let mut missing_receipt = snapshot;
    missing_receipt.receipts[0].entries[0].receipt = Default::default();
    assert!(ThreadState::try_from(missing_receipt).is_err());
}

#[test]
fn malformed_receipts_fail_on_event_application_and_restore() {
    let mut create = post();
    create.idempotency_key = Some("request".into());
    let mut event = ThreadState::default().decide(&write(&create)).unwrap().remove(0);
    let state = ThreadState::default().evolve(&event).unwrap();
    let mut snapshot = state_v1::ThreadStateSnapshot::from(state);
    let receipt = event.receipt.as_option_mut().unwrap();
    receipt.fingerprint.clear();
    snapshot.receipts[0].entries[0].receipt = receipt.clone().into();
    assert_eq!(
        ThreadState::try_from(snapshot),
        Err(ThreadError::Invalid("message receipt"))
    );
    assert_eq!(
        ThreadState::default().evolve(&event),
        Err(ThreadError::Invalid("message receipt"))
    );
}
