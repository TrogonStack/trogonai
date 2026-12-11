use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_agent::model_call_hook::{AdoptedTranscript, AdoptedTranscripts, TranscriptAdoptionError};
use trogonai_harness_agent::runtime_deps::SessionWriterLostError;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::DurableSessionPreferences;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, Mode, SessionChildCapability};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::layout::{self, WorkspaceRoot as SessionWorkspaceRoot};
use trogonai_harness_session::log::Options;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::native_writable::NativeWritableSession;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::{EffortName, Message, ModelId, ReasoningEffort, SessionId, UnixMillis};

use super::SessionTranscripts;
use crate::active_session::SessionLog;

fn writable_session() -> NativeWritableSession {
    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(FixedClock::new());
    let timer = FixedTimer::on(FixedClock::new());
    let entropy = FixedEntropy::zeroed();
    let cancel = CancelToken::new();
    let tracer = Arc::new(Tracer::disabled());
    let host = SessionHost {
        clock: &clock,
        timer: &timer,
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let state = DurableSessionState::new(
        SessionId::new("s1").expect("a static session id"),
        SessionWorkspaceRoot::new("/w").expect("an absolute workspace root"),
        UnixMillis::new(100),
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort level")),
            fast_mode: false,
        },
    );
    let sessions_root = std::path::Path::new("/home/ada");
    let root = SessionsRoot::over(
        PrivateStore::new(MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR)),
        sessions_root,
        OpenMode::Writable,
    );
    let mut writable =
        block_on(root.start_writable_session(state, &Options::default(), &host)).expect("a fresh session starts");
    // What a production start installs, done by hand because that layer is
    // private to the session crate.
    let display_path = layout::session_dir(sessions_root, writable.log().session_id());
    let capability = block_on(SessionChildCapability::init(
        writable.log().store().handle().clone(),
        display_path.to_string_lossy(),
        Mode::Writable,
    ))
    .expect("a fresh session's directory accepts a child capability");
    writable.install_child_capability(capability);
    NativeWritableSession::from_event_log(writable)
}

fn transcripts(log: &SessionLog) -> SessionTranscripts {
    SessionTranscripts::new(log.clone(), Rc::new(crate::fixture::server_host()))
}

fn replies(count: u64) -> NonZeroU64 {
    NonZeroU64::new(count).expect("a nonzero count")
}

fn edited() -> AdoptedTranscript {
    AdoptedTranscript {
        messages: vec![
            Message::system("prompt"),
            Message::user("shorter"),
            Message::Assistant {
                content: Some("done".to_owned()),
                tool_calls: Vec::new(),
                provider_replay: None,
                standalone_response: true,
            },
        ],
        replies: replies(1),
    }
}

fn adopted_records(log: &SessionLog) -> Option<String> {
    block_on(log.lock()).as_ref().and_then(|writable| {
        writable
            .state()
            .adopted_transcript
            .current()
            .map(|record| record.handle().to_owned())
    })
}

#[test]
fn an_adopted_transcript_is_read_back_exactly_as_it_was_sent() {
    let log = SessionLog::writable(writable_session());
    let kept = transcripts(&log);

    block_on(kept.adopt(&edited())).expect("the transcript is kept");

    // A fresh reader holds nothing in memory, the way a turn after a reload
    // starts.
    assert_eq!(block_on(transcripts(&log).latest()), Some(edited()));
    let handle = adopted_records(&log).expect("the log records the adoption");
    assert!(handle.starts_with("transcript-"), "{handle}");
}

#[test]
fn the_last_adopted_transcript_is_the_one_read_back() {
    let log = SessionLog::writable(writable_session());
    let kept = transcripts(&log);
    let mut later = edited();
    later.messages.push(Message::user("next"));
    later.messages.push(Message::Assistant {
        content: Some("again".to_owned()),
        tool_calls: Vec::new(),
        provider_replay: None,
        standalone_response: true,
    });
    later.replies = replies(2);

    block_on(kept.adopt(&edited())).expect("the first transcript is kept");
    block_on(kept.adopt(&later)).expect("the second transcript is kept");

    assert_eq!(block_on(kept.latest()), Some(later));
}

#[test]
fn a_session_that_adopted_nothing_reads_back_nothing() {
    let log = SessionLog::writable(writable_session());

    assert_eq!(block_on(transcripts(&log).latest()), None);
    assert_eq!(adopted_records(&log), None);
}

#[test]
fn a_session_whose_writer_is_gone_stops_the_turn_and_records_nothing() {
    let log = SessionLog::writable(writable_session());
    block_on(log.lock()).as_mut().expect("a writable log").log_mut().park();

    let refused = block_on(transcripts(&log).adopt(&edited()));

    assert_eq!(
        refused,
        Err(TranscriptAdoptionError::WriterLost(
            SessionWriterLostError::WriterParked
        ))
    );
    assert_eq!(adopted_records(&log), None);
}

#[test]
fn a_session_without_a_log_keeps_nothing_and_reads_back_nothing() {
    let log = SessionLog::absent();
    let kept = transcripts(&log);

    assert!(matches!(
        block_on(kept.adopt(&edited())),
        Err(TranscriptAdoptionError::Unsaved(_))
    ));
    assert_eq!(block_on(kept.latest()), None);
}

#[test]
fn content_that_no_longer_matches_its_digest_is_not_read_back() {
    let log = SessionLog::writable(writable_session());
    let kept = transcripts(&log);
    block_on(kept.adopt(&edited())).expect("the transcript is kept");
    let handle = adopted_records(&log).expect("the log records the adoption");
    {
        let mut guard = block_on(log.lock());
        let capability = guard
            .as_mut()
            .expect("a writable log")
            .child_capability()
            .expect("the session keeps files beside its log");
        let name = ManagedName::new(handle.as_str()).expect("a managed name");
        block_on(capability.atomic_replace(ManagedChildKind::ToolResults, &name, b"[]")).expect("the file is replaced");
    }

    assert_eq!(block_on(kept.latest()), None);
}
