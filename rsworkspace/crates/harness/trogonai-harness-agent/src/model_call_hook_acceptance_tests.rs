use super::*;
use crate::model_call_hook::{
    AdoptedTranscript, AdoptedTranscripts, CallMessages, ModelCallHook, ModelCallIndex, ModelCallReport,
    TranscriptAdoptionError, adopted_reply,
};
use crate::runtime_config::{StepLimitPolicy, TurnPolicy};
use trogonai_harness_types::ProviderUsage;

type Replacement = fn(ModelCallIndex, &[Message]) -> Vec<Message>;

/// A hook that does what it was built to do and remembers each time it was asked.
#[derive(Default)]
struct Watching {
    replacement: Option<Replacement>,
    note: Option<String>,
    meters: bool,
    asked: Mutex<Vec<(ModelCallIndex, Vec<Message>)>>,
    refused: Mutex<Vec<(ModelCallIndex, String)>>,
    reports: Mutex<Vec<Reported>>,
}

#[derive(Debug, Clone, PartialEq)]
struct Reported {
    call: ModelCallIndex,
    usage: ProviderUsage,
    replaced: bool,
    sent: Vec<Message>,
}

impl Watching {
    fn asked(&self) -> Vec<(ModelCallIndex, Vec<Message>)> {
        self.asked.lock().expect("nothing else holds this").clone()
    }

    fn refused(&self) -> Vec<(ModelCallIndex, String)> {
        self.refused.lock().expect("nothing else holds this").clone()
    }

    fn reports(&self) -> Vec<Reported> {
        self.reports.lock().expect("nothing else holds this").clone()
    }
}

#[async_trait(?Send)]
impl ModelCallHook for Watching {
    async fn before_call(&self, call: ModelCallIndex, assembled: &[Message]) -> CallMessages {
        self.asked
            .lock()
            .expect("nothing else holds this")
            .push((call, assembled.to_vec()));
        self.replacement.map_or(CallMessages::Keep, |replace| {
            CallMessages::Replace(replace(call, assembled))
        })
    }

    async fn rejected(&self, call: ModelCallIndex, error: &ProviderError) -> Option<String> {
        self.refused
            .lock()
            .expect("nothing else holds this")
            .push((call, error.to_string()));
        self.note.clone()
    }

    async fn after_call(&self, report: &ModelCallReport<'_>) -> Option<String> {
        self.reports.lock().expect("nothing else holds this").push(Reported {
            call: report.call,
            usage: report.usage,
            replaced: report.replaced,
            sent: report.sent.to_vec(),
        });
        self.meters.then(|| {
            format!(
                "call {} read {} tokens",
                report.call.call,
                report.usage.input_tokens.unwrap_or_default()
            )
        })
    }
}

/// The turn's own layout, led by a line naming the call it was laid out for.
fn marked(call: ModelCallIndex, assembled: &[Message]) -> Vec<Message> {
    let mut messages = vec![Message::system(format!("hook marker {}", call.call))];
    messages.extend(assembled.iter().cloned());
    messages
}

fn nothing(_call: ModelCallIndex, _assembled: &[Message]) -> Vec<Message> {
    Vec::new()
}

fn hooked_rig(hook: &Arc<Watching>) -> Rig {
    let mut rig = Rig::new();
    rig.model_call = Some(hook.clone());
    rig
}

/// A session that keeps every transcript it is handed, unless scripted to refuse, and
/// remembers each time it was asked.
#[derive(Default)]
struct Keeping {
    latest: Option<AdoptedTranscript>,
    refusal: Option<TranscriptAdoptionError>,
    read: Mutex<usize>,
    kept: Mutex<Vec<AdoptedTranscript>>,
}

impl Keeping {
    fn holding(latest: AdoptedTranscript) -> Arc<Self> {
        Arc::new(Self {
            latest: Some(latest),
            ..Self::default()
        })
    }

    fn read(&self) -> usize {
        *self.read.lock().expect("nothing else holds this")
    }

    fn kept(&self) -> Vec<AdoptedTranscript> {
        self.kept.lock().expect("nothing else holds this").clone()
    }
}

#[async_trait(?Send)]
impl AdoptedTranscripts for Keeping {
    async fn latest(&self) -> Option<AdoptedTranscript> {
        *self.read.lock().expect("nothing else holds this") += 1;
        self.latest.clone()
    }

    async fn adopt(&self, transcript: &AdoptedTranscript) -> Result<(), TranscriptAdoptionError> {
        if let Some(refusal) = self.refusal.clone() {
            return Err(refusal);
        }
        self.kept
            .lock()
            .expect("nothing else holds this")
            .push(transcript.clone());
        Ok(())
    }
}

fn keeping_rig(hook: &Arc<Watching>, session: &Arc<Keeping>) -> Rig {
    let mut rig = hooked_rig(hook);
    rig.adoptions = Some(session.clone());
    rig
}

fn replies_in(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|message| matches!(message, Message::Assistant { .. }))
        .count()
}

/// Where the `nth` reply of `messages` sits, counting from one.
fn reply_at(messages: &[Message], nth: usize) -> usize {
    messages
        .iter()
        .enumerate()
        .filter(|(_, message)| matches!(message, Message::Assistant { .. }))
        .nth(nth - 1)
        .map(|(index, _)| index)
        .expect("the layout holds that many replies")
}

fn body(request: &ProviderRequest) -> String {
    trogonai_harness_gateway::request_body(request).expect("serializable request")
}

fn refused_shape() -> ProviderError {
    ProviderError::BadRequest("messages failed validation".to_owned())
}

fn run_host_abort(config: &RuntimeConfig) -> Rig {
    struct Stop(Mutex<Vec<ModelCallIndex>>);

    #[async_trait(?Send)]
    impl ModelCallHook for Stop {
        async fn before_call(&self, call: ModelCallIndex, _: &[Message]) -> CallMessages {
            self.0.lock().unwrap().push(call);
            CallMessages::Abort
        }
    }

    let stop = Arc::new(Stop(Mutex::default()));
    let mut rig = Rig::new();
    rig.model_call = Some(stop.clone());
    let provider = Answering::with(vec![answering(Some("never requested"), FinishReason::Stop)]);

    rig.run(config, &a_named_job(), &Serving(provider.clone()))
        .expect("the host ended the turn before dispatch");

    let calls = stop.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!((calls[0].call.get(), calls[0].attempt.get()), (1, 1));
    assert!(provider.requests().is_empty());
    assert!(rig.network_calls().is_empty());
    assert!(rig.traced().contains("outcome_kind=step_limit"), "{}", rig.traced());
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].turn.assistant_text(), Some(config.steps.notice.as_str()));
    drop(finished);
    rig
}

#[test]
fn cancellation_during_a_host_abort_interrupts_the_turn_without_a_limit_notice() {
    struct Cancel(trogonai_harness_host::CancelToken);

    #[async_trait(?Send)]
    impl ModelCallHook for Cancel {
        async fn before_call(&self, _: ModelCallIndex, _: &[Message]) -> CallMessages {
            self.0.cancel();
            CallMessages::Abort
        }
    }

    let config = a_config();
    let mut rig = Rig::new();
    rig.model_call = Some(Arc::new(Cancel(config.cancel.clone())));
    let provider = Answering::with(vec![]);
    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("the turn was cancelled");

    assert!(provider.requests().is_empty());
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Interrupted]);
    assert!(!rig.traced().contains("outcome_kind=step_limit"));
    assert!(rig.said.operational().is_empty());
}

#[test]
fn a_host_abort_fails_the_turn_with_the_default_step_notice() {
    let config = a_config();
    let rig = run_host_abort(&config);

    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert_eq!(rig.said.operational(), [format!("{}\n", config.steps.notice)]);
}

#[test]
fn a_host_abort_completes_the_turn_with_the_requested_step_notice() {
    let mut config = a_config();
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(2);
    TurnPolicy {
        on_limit: StepLimitPolicy::ReturnNotice("max_turns"),
        ..TurnPolicy::default()
    }
    .apply(&mut config);
    let rig = run_host_abort(&config);

    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(rig.said.text(), "max_turns=2 reached");
    assert!(rig.said.operational().is_empty());
}

#[test]
fn a_turn_without_a_hook_or_with_one_that_keeps_every_call_sends_the_same_bytes() {
    let config = a_config();
    let job = a_job_with_history();
    let unhooked = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    Rig::new()
        .run(&config, &job, &Serving(unhooked.clone()))
        .expect("the turn answered");

    for replacement in [None, Some(nothing as Replacement)] {
        let watching = Arc::new(Watching {
            replacement,
            ..Watching::default()
        });
        let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
        hooked_rig(&watching)
            .run(&config, &job, &Serving(provider.clone()))
            .expect("the turn answered");

        assert_eq!(body(&provider.requests()[0]), body(&unhooked.requests()[0]));
        let asked = watching.asked();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].1, unhooked.requests()[0].messages);
        assert!(!watching.reports()[0].replaced);
    }
}

#[test]
fn a_call_goes_out_with_the_messages_the_hook_put_in_place_of_the_turns() {
    let watching = Arc::new(Watching {
        replacement: Some(marked),
        ..Watching::default()
    });
    let rig = hooked_rig(&watching);
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);

    rig.run(&a_config(), &a_job_with_history(), &Serving(provider.clone()))
        .expect("the turn answered");

    let asked = watching.asked();
    assert_eq!(asked.len(), 1);
    let (call, assembled) = &asked[0];
    assert_eq!(provider.requests()[0].messages, marked(*call, assembled));
    let reports = watching.reports();
    assert!(reports[0].replaced);
    assert_eq!(reports[0].sent, provider.requests()[0].messages);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_refused_replacement_is_asked_once_more_on_the_turns_own_messages_and_the_hooks_note() {
    let watching = Arc::new(Watching {
        replacement: Some(marked),
        note: Some("the rewritten history was refused".to_owned()),
        ..Watching::default()
    });
    let rig = hooked_rig(&watching);
    let provider = Answering::scripted(vec![
        Err(refused_shape()),
        Ok(answering(
            Some("answered on the turn's own messages"),
            FinishReason::Stop,
        )),
    ]);

    rig.run(&a_config(), &a_job_with_history(), &Serving(provider.clone()))
        .expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(sent(&requests[0]).contains("hook marker 1"));
    assert!(!sent(&requests[1]).contains("hook marker"));
    assert!(sent(&requests[1]).contains("the rewritten history was refused"));
    assert!(sent(&requests[1]).contains("earlier ask 0"));
    let prompt = last_user_text(&requests[0]).expect("the turn's prompt went out");
    let resent = last_user_text(&requests[1]).expect("the turn's prompt went out again");
    assert!(resent.starts_with(&prompt), "{resent}");
    assert!(resent.contains("the rewritten history was refused"), "{resent}");
    let refused = watching.refused();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].0.call.get(), 1);
    assert_eq!(
        watching.asked().len(),
        1,
        "the call sent back is not offered for replacing again"
    );
    let reports = watching.reports();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].call.call.get(), 2);
    assert_eq!(reports[0].call.attempt.get(), 2);
    assert!(!reports[0].replaced);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_refusal_after_an_accepted_replacement_goes_back_to_what_the_provider_last_took() {
    let watching = Arc::new(Watching {
        replacement: Some(marked),
        note: Some("the rewritten history was refused".to_owned()),
        ..Watching::default()
    });
    let rig = hooked_rig(&watching);
    let provider = Answering::scripted(vec![
        Ok(ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("q-call", "peek_file")],
            ..answering(Some("looking first"), FinishReason::ToolCalls)
        }),
        Err(refused_shape()),
        Ok(answering(Some("done"), FinishReason::Stop)),
    ]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(sent(&requests[1]).contains("hook marker 2"));
    let restored = sent(&requests[2]);
    assert!(restored.contains("hook marker 1"), "{restored}");
    assert!(!restored.contains("hook marker 2"), "{restored}");
    assert!(restored.contains("q-call"), "{restored}");
    assert!(restored.contains("the rewritten history was refused"), "{restored}");
    assert_eq!(watching.asked().len(), 2);
    assert_eq!(watching.refused().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_refusal_the_hook_has_nothing_to_say_about_ends_the_turn_as_it_would_have() {
    let watching = Arc::new(Watching {
        replacement: Some(marked),
        ..Watching::default()
    });
    let rig = hooked_rig(&watching);
    let provider = Answering::scripted(vec![Err(refused_shape())]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("a refusal is an ending, not a failure");

    assert_eq!(provider.requests().len(), 1);
    assert_eq!(watching.refused().len(), 1);
    assert_eq!(rig.refusals.shown.lock().expect("nothing else holds this")[..], [400]);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}

#[test]
fn a_refusal_of_the_turns_own_messages_is_not_offered_to_the_hook() {
    let watching = Arc::new(Watching {
        note: Some("never asked".to_owned()),
        ..Watching::default()
    });
    let rig = hooked_rig(&watching);
    let provider = Answering::scripted(vec![Err(refused_shape())]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("a refusal is an ending, not a failure");

    assert_eq!(provider.requests().len(), 1);
    assert!(watching.refused().is_empty());
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}

#[test]
fn the_hook_hears_what_each_answered_call_used_and_its_line_is_shown() {
    let watching = Arc::new(Watching {
        meters: true,
        ..Watching::default()
    });
    let rig = hooked_rig(&watching);
    let usage = ProviderUsage {
        input_tokens: Some(1_200),
        output_tokens: Some(34),
        ..ProviderUsage::default()
    };
    let provider = Answering::with(vec![
        ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("q-call", "peek_file")],
            usage,
            ..answering(Some("looking first"), FinishReason::ToolCalls)
        },
        answering(Some("done"), FinishReason::Stop),
    ]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let reports = watching.reports();
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].usage, usage);
    assert_eq!(reports[0].sent, provider.requests()[0].messages);
    assert_eq!(
        reports
            .iter()
            .map(|report| (
                report.call.turn.get(),
                report.call.call.get(),
                report.call.attempt.get()
            ))
            .collect::<Vec<_>>(),
        [(1, 1, 1), (1, 2, 1)]
    );
    assert_ne!(reports[0].call.step, reports[1].call.step);
    let heard = rig.heard.said();
    assert!(heard.iter().any(|line| line == "call 1 read 1200 tokens"), "{heard:?}");
    assert!(heard.iter().any(|line| line == "call 2 read 0 tokens"), "{heard:?}");
}

#[test]
fn an_accepted_replacement_is_kept_for_the_session_exactly_once() {
    let watching = Arc::new(Watching {
        replacement: Some(marked),
        ..Watching::default()
    });
    let session = Arc::new(Keeping::default());
    let rig = keeping_rig(&watching, &session);
    let completion = answering(Some("done"), FinishReason::Stop);
    let provider = Answering::with(vec![completion.clone()]);

    rig.run(&a_config(), &a_job_with_history(), &Serving(provider.clone()))
        .expect("the turn answered");

    let kept = session.kept();
    assert_eq!(kept.len(), 1);
    let mut expected = provider.requests()[0].messages.clone();
    expected.push(adopted_reply(&completion));
    assert_eq!(kept[0].messages, expected);
    let laid_out = &watching.asked()[0].1;
    assert_eq!(
        usize::try_from(kept[0].replies.get()).expect("a small count"),
        replies_in(laid_out) + 1
    );
    assert_eq!(session.read(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_refused_replacement_is_never_kept() {
    for note in [Some("the rewritten history was refused".to_owned()), None] {
        let watching = Arc::new(Watching {
            replacement: Some(marked),
            note: note.clone(),
            ..Watching::default()
        });
        let session = Arc::new(Keeping::default());
        let rig = keeping_rig(&watching, &session);
        let provider = Answering::scripted(vec![
            Err(refused_shape()),
            Ok(answering(
                Some("answered on the turn's own messages"),
                FinishReason::Stop,
            )),
        ]);

        rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
            .expect("a refusal is handled, not a failure");

        assert_eq!(watching.refused().len(), 1);
        assert_eq!(provider.requests().len(), if note.is_some() { 2 } else { 1 });
        assert!(session.kept().is_empty(), "a refused replacement was kept: {note:?}");
    }
}

#[test]
fn a_turn_without_a_hook_neither_reads_nor_keeps_a_transcript() {
    let config = a_config();
    let job = a_job_with_history();
    let plain = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    Rig::new()
        .run(&config, &job, &Serving(plain.clone()))
        .expect("the turn answered");
    let mut edited = vec![Message::system("an edit the session kept")];
    edited.push(plain.requests()[0].messages[reply_at(&plain.requests()[0].messages, 1)].clone());
    let session = Keeping::holding(AdoptedTranscript {
        messages: edited,
        replies: NonZeroU64::MIN,
    });

    let mut rig = Rig::new();
    rig.adoptions = Some(session.clone());
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    rig.run(&config, &job, &Serving(provider.clone()))
        .expect("the turn answered");

    assert_eq!(body(&provider.requests()[0]), body(&plain.requests()[0]));
    assert_eq!(session.read(), 0);
    assert!(session.kept().is_empty());
}

#[test]
fn a_hook_that_replaces_nothing_leaves_nothing_to_keep() {
    for replacement in [None, Some(nothing as Replacement)] {
        let watching = Arc::new(Watching {
            replacement,
            ..Watching::default()
        });
        let session = Arc::new(Keeping::default());
        let provider = Answering::with(vec![
            ProviderCompletion {
                tool_calls: vec![crate::tool_batch::tests::call("q-call", "peek_file")],
                ..answering(Some("looking first"), FinishReason::ToolCalls)
            },
            answering(Some("done"), FinishReason::Stop),
        ]);

        keeping_rig(&watching, &session)
            .run(&a_config(), &a_named_job(), &Serving(provider.clone()))
            .expect("the turn answered");

        assert_eq!(provider.requests().len(), 2);
        assert!(session.kept().is_empty());
    }
}

#[test]
fn each_answered_replacement_is_kept_and_the_next_call_starts_from_the_last_one() {
    let watching = Arc::new(Watching {
        replacement: Some(marked),
        ..Watching::default()
    });
    let session = Arc::new(Keeping::default());
    let provider = Answering::with(vec![
        ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("q-call", "peek_file")],
            ..answering(Some("looking first"), FinishReason::ToolCalls)
        },
        answering(Some("done"), FinishReason::Stop),
    ]);

    keeping_rig(&watching, &session)
        .run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let kept = session.kept();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[1].replies.get(), kept[0].replies.get() + 1);
    let second = &watching.asked()[1].1;
    assert_eq!(second[0], Message::system("hook marker 1"));
    assert_eq!(
        second[..kept[0].messages.len() - 1],
        kept[0].messages[..kept[0].messages.len() - 1]
    );
    assert!(sent(&provider.requests()[1]).contains("hook marker 2"));
}

#[test]
fn the_next_turn_starts_from_the_transcript_the_session_kept_and_what_followed_it() {
    let config = a_config();
    let job = a_job_with_history();
    let plain = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    Rig::new()
        .run(&config, &job, &Serving(plain.clone()))
        .expect("the turn answered");
    let layout = plain.requests()[0].messages.clone();
    let anchor = reply_at(&layout, 3);
    let mut edited = vec![
        Message::system("an edit the session kept"),
        Message::user("earlier asks, summarised by the model"),
    ];
    edited.push(layout[anchor].clone());
    let adopted = AdoptedTranscript {
        messages: edited.clone(),
        replies: NonZeroU64::new(3).expect("three replies"),
    };
    let watching = Arc::new(Watching::default());
    let session = Keeping::holding(adopted);
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);

    keeping_rig(&watching, &session)
        .run(&config, &job, &Serving(provider.clone()))
        .expect("the turn answered");

    let mut expected = edited[..2].to_vec();
    expected.extend_from_slice(&layout[anchor..]);
    assert_eq!(provider.requests()[0].messages, expected);
    assert_eq!(
        watching.asked()[0].1,
        expected,
        "the hook is shown the replayed request"
    );
    assert!(watching.reports()[0].replaced);
    assert!(session.kept().is_empty(), "replaying what was kept keeps nothing new");
}

#[test]
fn a_kept_transcript_the_layout_no_longer_holds_the_reply_of_is_not_replayed() {
    let config = a_config();
    let job = a_job_with_history();
    let plain = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    Rig::new()
        .run(&config, &job, &Serving(plain.clone()))
        .expect("the turn answered");
    let layout = plain.requests()[0].messages.clone();
    let session = Keeping::holding(AdoptedTranscript {
        messages: vec![
            Message::system("an edit the session kept"),
            layout[reply_at(&layout, 3)].clone(),
        ],
        replies: NonZeroU64::new(2).expect("two replies"),
    });
    let watching = Arc::new(Watching::default());
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);

    keeping_rig(&watching, &session)
        .run(&config, &job, &Serving(provider.clone()))
        .expect("the turn answered");

    assert_eq!(body(&provider.requests()[0]), body(&plain.requests()[0]));
    assert!(!watching.reports()[0].replaced);
}

#[test]
fn a_session_that_can_no_longer_be_written_stops_the_turn_before_the_reply_is_acted_on() {
    let watching = Arc::new(Watching {
        replacement: Some(marked),
        ..Watching::default()
    });
    let session = Arc::new(Keeping {
        refusal: Some(TranscriptAdoptionError::WriterLost(
            SessionWriterLostError::WriterParked,
        )),
        ..Keeping::default()
    });
    let rig = keeping_rig(&watching, &session);
    let provider = Answering::with(vec![
        ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("unsaved-tool", "peek_file")],
            ..answering(None, FinishReason::ToolCalls)
        },
        answering(Some("never requested"), FinishReason::Stop),
    ]);

    let stopped = rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()));

    assert!(
        matches!(
            stopped,
            Err(TurnExecutionError::Attempting(AttemptLoopError::SessionWriterLost(
                SessionWriterLostError::WriterParked
            )))
        ),
        "the turn went on without its session: {stopped:?}"
    );
    assert!(crate::step_dispatch::tests::endings(&rig.rows).is_empty());
    assert_eq!(provider.requests().len(), 1);
    assert!(
        watching.reports().is_empty(),
        "the hook moved on from a reply the session lost"
    );
}

#[test]
fn a_transcript_that_could_not_be_kept_is_said_and_the_turn_goes_on() {
    let watching = Arc::new(Watching {
        replacement: Some(marked),
        ..Watching::default()
    });
    let session = Arc::new(Keeping {
        refusal: Some(TranscriptAdoptionError::Unsaved("the disk is full".to_owned())),
        ..Keeping::default()
    });
    let rig = keeping_rig(&watching, &session);
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let heard = rig.heard.said();
    assert!(heard.iter().any(|line| line.contains("the disk is full")), "{heard:?}");
    assert_eq!(watching.reports().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn history_window_overflow_cannot_restore_an_adopted_prefix_at_a_repeated_reply() {
    let mut job = a_job_with_history();
    for turn in &mut job.history {
        let HistoryTurn::Assistant(entry) = turn else {
            panic!("answered turn")
        };
        entry.assistant = "identical reply".into();
    }
    let session = Keeping::holding(AdoptedTranscript {
        messages: vec![
            Message::system("superseded edit"),
            Message::assistant(Some("identical reply".into()), vec![]),
        ],
        replies: NonZeroU64::MIN,
    });
    let watching = Arc::new(Watching::default());
    let provider = Answering::scripted(vec![
        Err(overflowed()),
        Ok(searched("check", "found", Some(FinishReason::ToolCalls))),
        Ok(answering(Some("done"), FinishReason::Stop)),
    ]);
    keeping_rig(&watching, &session)
        .run(&a_config(), &job, &Serving(provider.clone()))
        .expect("turn answered");
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(body(&requests[0]).contains("superseded edit"));
    for request in &requests[1..] {
        let text = body(request);
        assert!(!text.contains("superseded edit"));
        assert!(!text.contains("earlier ask 0"));
        assert!(text.contains("earlier ask 5"));
    }
}

#[test]
fn history_window_an_opening_trim_cannot_reanchor_an_edit_on_a_later_identical_answer() {
    let mut job = a_job_with_history();
    for turn in &mut job.history {
        let HistoryTurn::Assistant(entry) = turn else {
            panic!("answered turn")
        };
        entry.assistant = "identical reply".into();
    }
    let session = Keeping::holding(AdoptedTranscript {
        messages: vec![
            Message::system("superseded edit"),
            Message::assistant(Some("identical reply".into()), vec![]),
        ],
        replies: NonZeroU64::MIN,
    });
    let watching = Arc::new(Watching::default());
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    let mut config = a_config();
    config.history = crate::runtime_config::HistoryStrategy::ReserveTokens(u32::MAX);
    let mut rig = keeping_rig(&watching, &session);
    rig.catalog.capabilities =
        Some(Capabilities::for_model("rust/fixture1").with_context_window(std::num::NonZeroU32::new(32_000)));
    rig.run(&config, &job, &Serving(provider.clone())).expect("answer");
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    let text = body(&requests[0]);
    assert!(!text.contains("superseded edit"));
    assert!(!text.contains("earlier ask 0"));
    assert!(text.contains("earlier ask 5"));
}
