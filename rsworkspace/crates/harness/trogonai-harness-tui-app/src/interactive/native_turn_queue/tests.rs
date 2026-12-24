//! Tests for the native turn queue.

use super::*;
use std::future::Future;
use std::task::{Context, Poll};
use trogonai_harness_core::app::AppRuntimeComposition as _;
use trogonai_harness_core::app_pending_submission_runtime::PendingSubmissionEffects as _;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

fn capability(root: &Arc<MemoryPrivateDir>) -> SessionChildCapability {
    wait_for_queue_io(SessionChildCapability::init(
        root.clone(),
        "/session",
        trogonai_harness_session::child_store::Mode::Writable,
    ))
    .unwrap()
}

fn pending(id: u64, phase: Phase, text: &str) -> Record {
    Record {
        id: DurableTurnId(id),
        phase,
        kind: InputKind::Prompt,
        input: trogonai_harness_types::UserTurn {
            text: text.into(),
            images: Vec::new(),
            work_id: None,
            message_id: None,
            operations: Vec::new(),
        },
        skills: Vec::new(),
        live_turn: Some(trogonai_harness_types::TurnId::new(id)),
    }
}

fn loaded(root: &Arc<MemoryPrivateDir>) -> NativeTurnQueue {
    let mut queue = NativeTurnQueue::required();
    queue
        .load(SessionId::new("queue-session").unwrap(), capability(root))
        .unwrap();
    queue
}

fn saved_skill_then_valid_input(runtime: &NativeAppRuntimeComposition<'_>) {
    let mut startup = runtime.startup.lock().unwrap();
    Arc::make_mut(startup.as_mut().unwrap()).credential = Some(trogonai_harness_auth::SelectedCredential::new(
        trogonai_harness_types::Credential::new("queue-fixture-token").unwrap(),
        trogonai_harness_types::config::CredentialSource::AiGatewayApiKey,
    ));
    drop(startup);
    runtime.restore_durable_queue().unwrap();
    runtime
        .with_durable_queue(|queue| {
            let mut unavailable = pending(1, Phase::Pending, "missing task");
            unavailable.live_turn = None;
            unavailable.skills.push(SkillInput {
                start: 0,
                end: 7,
                name: "missing".into(),
                path: "/skills/uninstalled/SKILL.md".into(),
                owns_trailing_separator: false,
            });
            let mut valid = pending(2, Phase::Pending, "continue valid pending work");
            valid.live_turn = None;
            queue.persist(Document {
                version: 1,
                next_id: 3,
                records: vec![unavailable, valid],
            })
        })
        .unwrap()
        .unwrap();
    runtime.restore_durable_queue().unwrap();
}

#[test]
fn an_unavailable_saved_skill_cannot_starve_valid_pending_input() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        saved_skill_then_valid_input(runtime);
        futures_executor::block_on(trogonai_harness_core::app::AppRuntimeComposition::handle_command(
            runtime,
            "/queue resume",
        ))
        .expect("one rejected saved input must not prevent valid sibling admission");
        let records = runtime
            .with_durable_queue(|queue| Ok(queue.document.records.clone()))
            .unwrap()
            .unwrap();
        assert_eq!(records[0].phase, Phase::Interrupted);
        assert_eq!(records[0].input.text, "missing task");
        assert_eq!(records[0].skills[0].name, "missing");
        assert!(runtime.transcript.lock().unwrap().entries().iter().any(|entry| {
                matches!(entry, trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, tone: trogonai_harness_types::NoticeTone::Warning, .. }
                    if body.contains("saved skill") && body.contains("manual"))
            }), "rejected input needs a truthful operator warning");
        let prompt = runtime
            .worker
            .lock()
            .unwrap()
            .try_take_next_prompt(&runtime.tracer)
            .expect("the valid sibling is admitted");
        assert_eq!(prompt.prompt, "continue valid pending work");
        let valid_turn = prompt.turn_id;
        *runtime.pending_finished_prompt.lock().unwrap() = Some(FinishedPrompt::new(HistoryTurn::Assistant(Box::new(
            trogonai_harness_types::history::AssistantHistoryTurn::new(
                trogonai_harness_types::UserTurn::new("continue valid pending work"),
                "valid sibling completed",
            ),
        ))));
        runtime.process_queued_prompt_sync(prompt).unwrap();
        let finished = runtime
            .worker
            .lock()
            .unwrap()
            .take_events()
            .into_iter()
            .find_map(|event| match event {
                WorkerEvent::FinishPrompt(finished) => Some(*finished),
                _ => None,
            })
            .unwrap();
        assert_eq!(finished.queued_turn_id, Some(valid_turn));
        trogonai_harness_core::app::AppRuntimeComposition::append_finished_prompt(runtime, finished).unwrap();
        runtime.flush_durable_queue_commits().unwrap();
        runtime.worker.lock().unwrap().finish_processing(&runtime.tracer);
        runtime.restore_durable_queue().unwrap();
        futures_executor::block_on(trogonai_harness_core::app::AppRuntimeComposition::handle_command(
            runtime,
            "/queue resume",
        ))
        .unwrap();
        assert_eq!(
            runtime.worker.lock().unwrap().queued_prompt_count(),
            0,
            "reopen must not redeliver rejected input"
        );
        let records = runtime
            .with_durable_queue(|queue| Ok(queue.document.records.clone()))
            .unwrap()
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].phase, Phase::Interrupted);
        assert_eq!(records[0].input.text, "missing task");
    });
}

#[test]
fn failed_quarantine_durability_refuses_sibling_admission() {
    super::super::tests::with_native_writable_tool_result_runtime_and_faults(|runtime, faults| {
        saved_skill_then_valid_input(runtime);
        faults.fail_file_sync();
        let error = futures_executor::block_on(trogonai_harness_core::app::AppRuntimeComposition::handle_command(
            runtime,
            "/queue resume",
        ))
        .unwrap_err();
        assert!(error.contains("not durably confirmed"), "{error}");
        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
    });
}

fn stale_review_input_is_refused(reacquire: bool) {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        saved_skill_then_valid_input(runtime);
        let owner = runtime
            .with_durable_queue(|queue| {
                Ok(AcceptedOwner {
                    session: queue.session.clone().unwrap(),
                    writer: queue.writer_lease.clone(),
                })
            })
            .unwrap()
            .unwrap();
        if reacquire {
            let mut slot = runtime.writable.lock().unwrap();
            let writable = slot.as_mut().unwrap();
            writable.log_mut().park();
            wait_for_queue_io(
                writable
                    .log_mut()
                    .unpark(runtime.clock, runtime.timer.as_ref(), &runtime.cancel),
            )
            .unwrap();
        } else {
            runtime.writable.lock().unwrap().take();
            runtime.session_persistence.lock().unwrap().replace_writable(None);
            futures_executor::block_on(runtime.start_fresh_writable()).unwrap();
        }
        runtime
            .with_durable_queue(|queue| {
                let mut current = pending(2, Phase::Pending, "current scope input");
                current.live_turn = None;
                queue.persist(Document {
                    version: 1,
                    next_id: 3,
                    records: vec![current],
                })
            })
            .unwrap()
            .unwrap();
        let prompt = QueuedPrompt::new(
            "stale reviewed input",
            PromptRoute {
                model: ModelId::new(DEFAULT_MODEL).unwrap(),
                authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
                credential_source: None,
            },
            PermissionSnapshot {
                mode: PermissionMode::Ask,
            },
        );
        let error = runtime
            .enqueue_durable_prompt(
                prompt,
                Some(ReviewedInput {
                    id: DurableTurnId(2),
                    owner: &owner,
                }),
            )
            .unwrap_err();
        assert!(error.contains("changed during review"), "{error}");
        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
        let records = runtime
            .with_durable_queue(|queue| Ok(queue.document.records.clone()))
            .unwrap()
            .unwrap();
        assert_eq!(records[0].input.text, "current scope input");
        assert_eq!(records[0].phase, Phase::Pending);
        assert!(records[0].live_turn.is_none());
    });
}

#[test]
fn a_stale_review_cannot_admit_after_a_session_change() {
    stale_review_input_is_refused(false);
}

#[test]
fn a_stale_review_cannot_admit_after_writer_reacquisition() {
    stale_review_input_is_refused(true);
}

#[test]
fn reopening_keeps_pending_but_never_replays_running_input() {
    let root = MemoryPrivateDir::new();
    let mut queue = loaded(&root);
    queue
        .persist(Document {
            version: 1,
            next_id: 3,
            records: vec![
                pending(1, Phase::Running, "possibly executed"),
                pending(2, Phase::Pending, "never started"),
            ],
        })
        .unwrap();
    drop(queue);
    let queue = loaded(&root);
    assert_eq!(queue.document.records[0].phase, Phase::Interrupted);
    assert_eq!(queue.document.records[1].phase, Phase::Pending);
    assert!(queue.document.records.iter().all(|record| record.live_turn.is_none()));
    assert_eq!(queue.document.next_id, 3);
    let file = wait_for_queue_io(capability(&root).open_file_read_only(
        ManagedChildKind::TurnQueue,
        &queue_name().expect("the turn queue name is valid"),
    ))
    .unwrap();
    let bytes = wait_for_queue_io(file.read_to_end(MAX_QUEUE_BYTES)).unwrap();
    assert!(!String::from_utf8(bytes).unwrap().contains("live_turn"));
}

#[test]
fn an_unconfirmed_write_blocks_later_publication_until_reopen() {
    let root = MemoryPrivateDir::new();
    let mut queue = loaded(&root);
    queue.persist(Document::default()).unwrap();
    root.faults().fail_dir_sync_at(1);
    let candidate = Document {
        version: 1,
        next_id: 2,
        records: vec![pending(1, Phase::Pending, "review uncertain acceptance")],
    };
    assert!(
        queue
            .persist(candidate.clone())
            .unwrap_err()
            .contains("not durably confirmed")
    );
    assert!(queue.document.records.is_empty());
    assert!(queue.persist(Document::default()).is_err());
    let reopened = loaded(&root);
    assert_eq!(reopened.document.records[0].input.text, candidate.records[0].input.text);
    assert_eq!(reopened.document.records[0].phase, Phase::Pending);
    assert!(reopened.document.records[0].live_turn.is_none());
}

#[test]
fn unsafe_parent_is_refused_without_admitting_or_overwriting_input() {
    let root = MemoryPrivateDir::new();
    root.put_symlink("turn-queue");
    let mut queue = NativeTurnQueue::required();
    assert!(
        queue
            .load(SessionId::new("queue-session").unwrap(), capability(&root))
            .is_err()
    );
    assert!(queue.document.records.is_empty());
}

#[test]
fn rejected_oversized_input_preserves_the_previous_queue() {
    let root = MemoryPrivateDir::new();
    let mut queue = loaded(&root);
    queue
        .persist(Document {
            version: 1,
            next_id: 2,
            records: vec![pending(1, Phase::Pending, "keep this input")],
        })
        .unwrap();
    let mut candidate = queue.document.clone();
    candidate
        .records
        .push(pending(2, Phase::Pending, &"x".repeat(MAX_QUEUE_BYTES)));
    candidate.next_id = 3;
    assert!(queue.persist(candidate).is_err());
    let queue = loaded(&root);
    assert_eq!(queue.document.records.len(), 1);
    assert_eq!(queue.document.records[0].input.text, "keep this input");
}

#[test]
fn durable_inputs_keep_image_only_and_skill_data_without_runtime_authority() {
    let mut record = pending(1, Phase::Pending, "skill text");
    record.skills.push(SkillInput {
        start: 0,
        end: 5,
        name: "skill".into(),
        path: PathBuf::from("/skills/skill"),
        owns_trailing_separator: true,
    });
    record.input.images.push(trogonai_harness_types::ImageAttachment {
        id: 7,
        path: "/source.png".into(),
        media_type: "image/png".into(),
        snapshot_path: Some("/session/images/snapshot.png".into()),
        snapshot_sha256: Some("a".repeat(64)),
    });
    let mut document = Document {
        version: 1,
        next_id: 2,
        records: vec![record],
    };
    let bytes = serde_json::to_vec(&document).unwrap();
    let decoded: Document = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(decoded.records[0].skills[0].name, "skill");
    assert_eq!(decoded.records[0].input.images[0].id, 7);
    let text = String::from_utf8(bytes).unwrap();
    for authority in ["authorization", "permission", "grants", "live_turn"] {
        assert!(!text.contains(authority));
    }
    document.records[0].input.text.clear();
    document.records[0].skills.clear();
    assert!(validate(&document).is_ok());
}

fn stage_finished_event(runtime: &NativeAppRuntimeComposition<'_>) -> FinishedPrompt {
    let input = "durable commit boundary";
    let prompt = QueuedPrompt::new(
        input,
        PromptRoute {
            model: ModelId::new(DEFAULT_MODEL).unwrap(),
            authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
            credential_source: None,
        },
        PermissionSnapshot {
            mode: PermissionMode::Ask,
        },
    );
    runtime.enqueue_durable_prompt(prompt, None).unwrap();
    let prompt = runtime
        .worker
        .lock()
        .unwrap()
        .try_take_next_prompt(&runtime.tracer)
        .unwrap();
    *runtime.pending_finished_prompt.lock().unwrap() = Some(FinishedPrompt::new(HistoryTurn::Assistant(Box::new(
        trogonai_harness_types::history::AssistantHistoryTurn::new(
            trogonai_harness_types::UserTurn::new(input),
            "saved answer",
        ),
    ))));
    runtime.process_queued_prompt_sync(prompt).unwrap();
    runtime
        .worker
        .lock()
        .unwrap()
        .take_events()
        .into_iter()
        .find_map(|event| match event {
            WorkerEvent::FinishPrompt(finished) => Some(*finished),
            _ => None,
        })
        .expect("the completion is queued for UI persistence")
}

#[test]
fn publishing_a_finished_event_keeps_intent_until_the_session_commit() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        let finished = stage_finished_event(runtime);
        let before = runtime
            .with_durable_queue(|queue| Ok(queue.document.records.clone()))
            .unwrap()
            .unwrap();
        assert_eq!(before.len(), 1, "publication is not durable acknowledgment");
        assert_eq!(before[0].phase, Phase::Running);
        trogonai_harness_core::app::AppRuntimeComposition::append_finished_prompt(runtime, finished).unwrap();
        runtime.flush_durable_queue_commits().unwrap();
        assert!(
            runtime
                .with_durable_queue(|queue| Ok(queue.document.records.is_empty()))
                .unwrap()
                .unwrap()
        );
    });
}

#[test]
fn failed_session_commit_retains_the_inspectable_running_intent() {
    super::super::tests::with_native_writable_tool_result_runtime_and_faults(|runtime, faults| {
        let finished = stage_finished_event(runtime);
        faults.fail_file_sync();
        assert!(trogonai_harness_core::app::AppRuntimeComposition::append_finished_prompt(runtime, finished).is_err());
        assert!(runtime.durable_queue.lock().unwrap().committed.is_empty());
        let queue = runtime.durable_queue.lock().unwrap();
        assert_eq!(queue.document.records.len(), 1);
        assert_eq!(queue.document.records[0].phase, Phase::Running);
    });
}

#[test]
fn session_transition_refuses_an_input_admitted_by_the_previous_session() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        let prompt = QueuedPrompt::new(
            "old session input",
            PromptRoute {
                model: ModelId::new(DEFAULT_MODEL).unwrap(),
                authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
                credential_source: None,
            },
            PermissionSnapshot {
                mode: PermissionMode::Ask,
            },
        );
        runtime.enqueue_durable_prompt(prompt, None).unwrap();
        let prompt = runtime
            .worker
            .lock()
            .unwrap()
            .try_take_next_prompt(&runtime.tracer)
            .unwrap();
        let old_id = runtime.live_session_id().unwrap();
        runtime.worker.lock().unwrap().finish_processing(&runtime.tracer);
        futures_executor::block_on(runtime.start_fresh_writable()).unwrap();
        assert_ne!(runtime.live_session_id().unwrap(), old_id);
        assert!(
            runtime
                .process_queued_prompt_sync(prompt)
                .unwrap_err()
                .contains("different session")
        );
        assert!(runtime.processed_prompts.lock().unwrap().is_empty());
    });
}

#[test]
fn required_storage_refuses_admission_without_the_session_owner() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        runtime.restore_durable_queue().unwrap();
        runtime.writable.lock().unwrap().take();
        runtime.durable_queue.lock().unwrap().require_session = true;
        let prompt = QueuedPrompt::new(
            "must not enter memory alone",
            PromptRoute {
                model: ModelId::new(DEFAULT_MODEL).unwrap(),
                authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
                credential_source: None,
            },
            PermissionSnapshot {
                mode: PermissionMode::Ask,
            },
        );
        assert!(runtime.enqueue_durable_prompt(prompt, None).is_err());
        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
        assert!(runtime.durable_queue.lock().unwrap().admitted_epochs.is_empty());
    });
}

#[test]
fn restored_terminal_commands_are_inspect_only_and_discard_is_durable() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        let prompt = QueuedPrompt::new(
            "!never-repeat-this",
            PromptRoute {
                model: ModelId::new(DEFAULT_MODEL).unwrap(),
                authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
                credential_source: None,
            },
            PermissionSnapshot {
                mode: PermissionMode::Ask,
            },
        );
        runtime
            .enqueue_durable_input(prompt, None, InputKind::TerminalCommand)
            .unwrap();
        runtime
            .worker
            .lock()
            .unwrap()
            .try_take_next_prompt(&runtime.tracer)
            .unwrap();
        runtime.restore_durable_queue().unwrap();
        runtime.handle_durable_queue("resume").unwrap();
        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
        assert!(runtime.durable_queue.lock().unwrap().admitted_epochs.is_empty());
        assert_eq!(
            runtime.durable_queue.lock().unwrap().document.records[0].phase,
            Phase::Interrupted
        );
        runtime.handle_durable_queue("discard").unwrap();
        runtime.restore_durable_queue().unwrap();
        assert!(runtime.durable_queue.lock().unwrap().document.records.is_empty());
    });
}

#[test]
fn consumed_prompt_authority_is_released_on_success_and_error_and_cannot_be_reacquired() {
    for succeed in [true, false] {
        super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
            let turn = waiting_prompt(runtime, "consume authority");
            let prompt = runtime
                .worker
                .lock()
                .unwrap()
                .try_take_next_prompt(&runtime.tracer)
                .unwrap();
            let mut owned = Arc::try_unwrap(runtime.owned_turn_runtime()).ok().unwrap();
            owned.run_queued_prompt = Arc::new(
                move |_, _, _| {
                    if succeed { Ok(()) } else { Err("runner refused".into()) }
                },
            );
            assert_eq!(owned.process_queued_prompt_sync(prompt.clone()).is_ok(), succeed);
            assert!(
                !runtime
                    .durable_queue
                    .lock()
                    .unwrap()
                    .admitted_epochs
                    .contains_key(&turn),
                "consumed authority must leave the pending metadata map"
            );
            assert!(
                owned.process_queued_prompt_sync(prompt).is_err(),
                "consumed authority cannot be refreshed"
            );
        });
    }
}

fn waiting_prompt(runtime: &NativeAppRuntimeComposition<'_>, text: &str) -> trogonai_harness_types::TurnId {
    runtime
        .enqueue_durable_prompt(
            QueuedPrompt::new(
                text,
                PromptRoute {
                    model: ModelId::new(DEFAULT_MODEL).unwrap(),
                    authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
                    credential_source: None,
                },
                PermissionSnapshot {
                    mode: PermissionMode::Ask,
                },
            ),
            None,
        )
        .unwrap();
    runtime
        .worker
        .lock()
        .unwrap()
        .queued_prompt_drafts()
        .last()
        .unwrap()
        .turn_id
}

#[test]
fn deleting_or_clearing_a_queued_draft_updates_its_durable_record() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        let turn_id = waiting_prompt(runtime, "delete this draft");
        let mut effects = NativeSubmissionEffects { runtime };
        assert!(effects.delete_queued_prompt(turn_id, &[]));
        runtime.restore_durable_queue().unwrap();
        assert!(runtime.durable_queue.lock().unwrap().document.records.is_empty());
        waiting_prompt(runtime, "clear this draft");
        waiting_prompt(runtime, "clear this draft too");
        effects.clear_queued_prompts(&[]);
        runtime.restore_durable_queue().unwrap();
        assert!(runtime.durable_queue.lock().unwrap().document.records.is_empty());
        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
        assert!(runtime.durable_queue.lock().unwrap().admitted_epochs.is_empty());
    });
}

#[test]
fn fresh_clear_and_reset_sessions_never_inherit_pending_input() {
    for action in ["new", "clear", "reset"] {
        super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
            waiting_prompt(runtime, "belongs to the replaced session");
            let old = runtime.live_session_id().unwrap();
            match action {
                "new" => futures_executor::block_on(runtime.new_session()),
                "clear" => futures_executor::block_on(runtime.clear_session()),
                _ => futures_executor::block_on(runtime.reset_session()),
            }
            .unwrap();
            assert_ne!(runtime.live_session_id().unwrap(), old);
            runtime.restore_durable_queue().unwrap();
            assert!(runtime.durable_queue.lock().unwrap().document.records.is_empty());
            assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
            assert!(runtime.durable_queue.lock().unwrap().admitted_epochs.is_empty());
        });
    }
}

#[test]
fn a_fork_does_not_copy_pending_input_into_the_forked_session() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        runtime.park_turn_writable();
        runtime
            .append_finished_prompt(FinishedPrompt::new(HistoryTurn::Assistant(Box::new(
                trogonai_harness_types::history::AssistantHistoryTurn::new(
                    trogonai_harness_types::UserTurn::new("seed prompt"),
                    "seed answer",
                ),
            ))))
            .unwrap();
        let source = runtime.live_session_id().unwrap();
        waiting_prompt(runtime, "pending on the source");
        futures_executor::block_on(
            runtime.fork_live_session(&source, trogonai_harness_session::fork::ForkTurn::new(1).unwrap()),
        )
        .unwrap();
        assert_ne!(runtime.live_session_id().unwrap(), source);
        runtime.restore_durable_queue().unwrap();
        assert!(runtime.durable_queue.lock().unwrap().document.records.is_empty());
        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
        assert!(runtime.durable_queue.lock().unwrap().admitted_epochs.is_empty());
    });
}

#[test]
fn a_discarded_old_publication_cannot_consume_the_new_sessions_commit() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        let old_finished = stage_finished_event(runtime);
        runtime.worker.lock().unwrap().finish_processing(&runtime.tracer);
        runtime.session_persistence.lock().unwrap().replace_writable(None);
        futures_executor::block_on(runtime.start_fresh_writable()).unwrap();
        drop(old_finished);
        let new_finished = stage_finished_event(runtime);
        runtime.append_finished_prompt(new_finished).unwrap();
        runtime.flush_durable_queue_commits().unwrap();
        assert!(
            runtime.durable_queue.lock().unwrap().document.records.is_empty(),
            "the new committed turn must receive its own durable acknowledgment"
        );
    });
}

#[test]
fn a_failed_publication_never_steals_the_next_same_session_acknowledgment() {
    super::super::tests::with_native_writable_tool_result_runtime_and_faults(|runtime, faults| {
        // A session's first turn syncs its derived title ahead of the log, and losing
        // that sync does not fail the turn. Title the session first, so the next sync
        // is the one that publishes the turn.
        let titled = stage_finished_event(runtime);
        runtime.append_finished_prompt(titled).unwrap();
        runtime.flush_durable_queue_commits().unwrap();
        runtime.worker.lock().unwrap().finish_processing(&runtime.tracer);
        let first = stage_finished_event(runtime);
        let first_id = runtime.durable_queue.lock().unwrap().document.records[0].id;
        faults.fail_file_sync_at(1);
        assert!(runtime.append_finished_prompt(first).is_err());
        faults.heal();
        runtime.worker.lock().unwrap().finish_processing(&runtime.tracer);
        let second = stage_finished_event(runtime);
        let second_id = runtime
            .durable_queue
            .lock()
            .unwrap()
            .document
            .records
            .last()
            .unwrap()
            .id;
        assert_ne!(first_id, second_id);
        runtime
            .append_finished_prompt(second)
            .expect("an explicit later append can reconcile the saved tail");
        runtime.flush_durable_queue_commits().unwrap();
        let queue = runtime.durable_queue.lock().unwrap();
        assert!(
            queue.document.records.iter().any(|record| record.id == first_id),
            "a failed publication keeps its own inspectable intent"
        );
        assert!(
            !queue.document.records.iter().any(|record| record.id == second_id),
            "the successful event receives its own acknowledgment"
        );
    });
}

#[test]
fn native_queue_admission_remains_durable_while_ask_borrows_the_writer() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        runtime.durable_queue.lock().unwrap().require_session = true;
        runtime.restore_durable_queue().unwrap();
        let config = trogonai_harness_cli::ask::test_fixtures::TestAskConfigDeps::new();
        let resolver = config.credential_resolver();
        let deps = trogonai_harness_cli::ask::test_fixtures::test_prompt_run_deps_with_process(
            trogonai_harness_cli::ask::test_fixtures::test_process_queued_prompt(),
        );
        let mut ask = trogonai_harness_cli::ask::run::AskContext::new(
            config.config(&resolver),
            deps,
            PathBuf::from("/workspace"),
        );
        ask.writable = Arc::clone(&runtime.writable);
        let released = std::cell::Cell::new(false);
        let mut borrow = Box::pin(ask.with_writable_session(|writer| async {
            std::future::poll_fn(|_| if released.get() { Poll::Ready(()) } else { Poll::Pending }).await;
            (writer, ())
        }));
        let waker = futures_util::task::noop_waker();
        assert!(borrow.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
        assert!(runtime.writable.lock().unwrap().is_none());
        assert!(runtime.session_persistence.lock().unwrap().writable().is_none());
        let admission = runtime.enqueue_durable_prompt(
            QueuedPrompt::new(
                "accepted during an awaited session borrow",
                PromptRoute {
                    model: ModelId::new(DEFAULT_MODEL).unwrap(),
                    authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
                    credential_source: None,
                },
                PermissionSnapshot {
                    mode: PermissionMode::Ask,
                },
            ),
            None,
        );
        released.set(true);
        futures_executor::block_on(borrow);
        assert!(
            admission.is_ok(),
            "the actual exclusive writer still exists in AskContext: {admission:?}"
        );
        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 1);
        runtime.restore_durable_queue().unwrap();
        assert_eq!(
            runtime.durable_queue.lock().unwrap().document.records[0].input.text,
            "accepted during an awaited session borrow"
        );
    });
}

#[test]
fn a_new_writer_generation_refuses_the_old_admitted_prompt() {
    super::super::tests::with_native_writable_tool_result_runtime(|runtime| {
        waiting_prompt(runtime, "review after writer ownership changes");
        let prompt = runtime
            .worker
            .lock()
            .unwrap()
            .try_take_next_prompt(&runtime.tracer)
            .unwrap();
        {
            let mut slot = runtime.writable.lock().unwrap();
            let writer = slot.as_mut().unwrap();
            writer.log_mut().park();
            wait_for_queue_io(
                writer
                    .log_mut()
                    .unpark(runtime.clock, runtime.timer.as_ref(), &runtime.cancel),
            )
            .unwrap();
        }
        let error = runtime.process_queued_prompt_sync(prompt).unwrap_err();
        assert!(error.contains("writer generation"));
        assert!(runtime.processed_prompts.lock().unwrap().is_empty());
        assert_eq!(
            runtime.durable_queue.lock().unwrap().document.records[0].phase,
            Phase::Pending
        );
    });
}

#[test]
fn malformed_or_future_saved_identities_are_refused() {
    let mut document = Document {
        version: 1,
        next_id: 3,
        records: vec![pending(1, Phase::Pending, "one"), pending(1, Phase::Pending, "two")],
    };
    assert!(validate(&document).is_err());
    document.records.pop();
    document.version = 2;
    assert!(validate(&document).is_err());
}
