use super::*;
use trogonai_harness_text::{PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_types::NoticeVisibility;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

#[derive(Default)]
struct Handler {
    cancelled: bool,
    fail_output: bool,
    fail_delivery: bool,
    active_turn: Option<TurnId>,
    output: Vec<(Option<ToolLifecycleId>, Stream, String)>,
    usage: CallbackUsage,
    notices: Vec<SemanticNotice>,
    lifecycle_events: Vec<ToolLifecycleEvent>,
    delivery_errors: Vec<&'static str>,
}

impl AppCallbackHandler for Handler {
    type Error = &'static str;
    type CommandStream = Stream;

    fn command_output_cancelled(&self) -> bool {
        self.cancelled
    }

    fn push_command_output(
        &mut self,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: Self::CommandStream,
        chunk: &str,
    ) -> Result<(), Self::Error> {
        if self.fail_output {
            return Err("queue closed");
        }
        self.output.push((lifecycle_id.cloned(), stream, chunk.to_owned()));
        Ok(())
    }

    fn callback_usage(&mut self) -> &mut CallbackUsage {
        &mut self.usage
    }

    fn push_semantic_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        if self.fail_delivery {
            return Err("delivery failed");
        }
        self.notices.push(notice);
        Ok(())
    }

    fn active_turn_id(&self) -> Option<TurnId> {
        self.active_turn
    }

    fn push_tool_lifecycle(&mut self, event: ToolLifecycleEvent) -> Result<(), Self::Error> {
        if self.fail_delivery {
            return Err("delivery failed");
        }
        self.lifecycle_events.push(event);
        Ok(())
    }

    fn handle_delivery_error(&mut self, error: Self::Error) {
        self.delivery_errors.push(error);
    }
}

fn lifecycle_id() -> ToolLifecycleId {
    ToolLifecycleId::new(
        TurnId::new(11),
        ToolCallId::new("command-output-callback").expect("a call id"),
    )
}

fn preview() -> FileChangePreview<String> {
    FileChangePreview::new(
        PreviewPath::new("tracked.txt".to_owned(), 0, false).expect("a preview path"),
        vec![
            PreviewRow::Deletion {
                old_line: Some(1),
                text: "before".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(1),
                text: "after".to_owned(),
            },
        ],
        PreviewSummary {
            additions: 1,
            deletions: 1,
            truncated: false,
        },
    )
    .expect("a valid preview")
}

#[test]
fn cancellation_drops_late_command_output_without_touching_the_queue() {
    let mut handler = Handler::default();
    let id = lifecycle_id();

    handler
        .on_command_output_chunk(Some(&id), Stream::Stdout, "visible")
        .expect("the queue accepts output");
    handler.cancelled = true;
    handler
        .on_command_output_chunk(Some(&id), Stream::Stderr, "late")
        .expect("cancelled output is ignored");

    assert_eq!(handler.output.len(), 1);
    assert_eq!(handler.output[0].2, "visible");
}

#[test]
fn command_output_queue_failures_are_returned_to_the_producer() {
    let mut handler = Handler {
        fail_output: true,
        ..Handler::default()
    };

    assert_eq!(
        handler.on_command_output_chunk(None, Stream::Stdout, "not queued"),
        Err("queue closed")
    );
    assert!(handler.output.is_empty());
}

#[test]
fn inner_search_usage_does_not_replace_outer_context_counters() {
    let mut handler = Handler::default();
    handler.on_usage(ProviderUsage {
        input_tokens: Some(100),
        output_tokens: Some(20),
        ..ProviderUsage::default()
    });
    handler.on_inner_tool_usage(
        "web_search",
        ToolUsage {
            input_tokens: 999,
            output_tokens: 888,
            web_search_requests: 3,
        },
    );

    assert_eq!(
        handler.usage,
        CallbackUsage {
            input_tokens: 100,
            output_tokens: 20,
            web_search_requests: 3,
        }
    );
}

#[test]
fn context_and_system_notices_keep_distinct_semantics() {
    let mut handler = Handler::default();
    handler
        .on_context_notice("[context] first\n[context] second")
        .expect("the context notice is queued");
    handler
        .on_system_notice("ordinary-system")
        .expect("the system notice is queued");

    assert_eq!(handler.notices[0].topic, "context");
    assert_eq!(handler.notices[0].tone, NoticeTone::Warning);
    assert_eq!(handler.notices[0].body, "first\nsecond");
    assert_eq!(handler.notices[0].visibility, NoticeVisibility::FullOnly);
    assert_eq!(handler.notices[1].topic, "system");
    assert_eq!(handler.notices[1].tone, NoticeTone::Neutral);
    assert_eq!(handler.notices[1].visibility, NoticeVisibility::CompactAndFull);
}

#[test]
fn web_progress_keeps_call_identity_and_requires_an_active_turn() {
    let mut handler = Handler {
        active_turn: Some(TurnId::new(41)),
        ..Handler::default()
    };
    let search_call = ToolCallId::new("search_call").expect("a search call");
    let fetch_call = ToolCallId::new("fetch_call").expect("a fetch call");

    handler.on_web_search_progress(
        &search_call,
        &WebSearchProgress::ResultsReceived {
            query: "current news".to_owned(),
            result_count: 3,
        },
    );
    handler.on_web_fetch_progress(
        &fetch_call,
        &WebFetchProgress::Converting("https://example.test/article".to_owned()),
    );

    assert_eq!(handler.lifecycle_events.len(), 2);
    let ToolLifecycleEvent::Progress { id, text } = &handler.lifecycle_events[0] else {
        panic!("search progress must remain typed lifecycle progress");
    };
    assert_eq!(id.turn, TurnId::new(41));
    assert_eq!(id.call, search_call);
    assert!(text.contains("Found 3 results"));
    let ToolLifecycleEvent::Progress { id, text } = &handler.lifecycle_events[1] else {
        panic!("fetch progress must remain typed lifecycle progress");
    };
    assert_eq!(id.call, fetch_call);
    assert!(text.contains("Converting"));

    handler.active_turn = None;
    handler.on_web_search_progress(
        &ToolCallId::new("unowned").expect("an unowned call"),
        &WebSearchProgress::QueryStarted("ignored".to_owned()),
    );
    assert_eq!(handler.lifecycle_events.len(), 2);
}

#[test]
fn mcp_progress_uses_the_supplied_lifecycle_even_without_an_active_turn() {
    let mut handler = Handler::default();
    let id = lifecycle_id();

    handler.on_mcp_progress(id.clone(), "MCP fixture halfway");

    assert_eq!(
        handler.lifecycle_events,
        vec![ToolLifecycleEvent::Progress {
            id,
            text: "\x1b[1m● MCP fixture halfway\x1b[0m".to_owned(),
        }]
    );
}

#[test]
fn callback_delivery_failures_are_observed_instead_of_silently_discarded() {
    let mut handler = Handler {
        fail_delivery: true,
        active_turn: Some(TurnId::new(5)),
        ..Handler::default()
    };

    handler.on_mcp_progress(lifecycle_id(), "halfway");
    handler.on_web_search_progress(
        &ToolCallId::new("search").expect("a search call"),
        &WebSearchProgress::QueryStarted("query".to_owned()),
    );

    assert_eq!(handler.delivery_errors, vec!["delivery failed"; 2]);
    assert!(handler.lifecycle_events.is_empty());
    assert!(handler.notices.is_empty());
}

#[test]
fn prepared_payload_keeps_the_compact_preview_and_complete_review() {
    let id = lifecycle_id();
    let payload = prepared_diff_payload(
        &preview(),
        Some(b"before\n"),
        Some(FileChangeFullView {
            after_content: b"after\n",
            lifecycle_id: &id,
        }),
        &FormatStyles::default().with_marker_accents("\x1b[38;5;71m", "\x1b[38;5;167m"),
    )
    .expect("the payload is representable");

    assert!(payload.preview.windows(5).any(|window| window == b"after"));
    assert_eq!(payload.additions, 1);
    assert_eq!(payload.deletions, 1);
    let full = payload.full.expect("a complete review");
    assert!(full.content().windows(6).any(|window| window == b"before"));
    assert!(full.content().windows(5).any(|window| window == b"after"));
}
