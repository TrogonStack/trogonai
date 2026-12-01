use std::sync::Mutex;

use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::ToolLifecycleEvent;

use super::*;
use crate::tool_presentation::LifecycleDeliveryFailedError;
use trogonai_harness_output::session_event::SessionEvent;
use trogonai_harness_types::service_tier::{ServedServiceTier, ServiceTierPreference};

/// Everything a stream was told to say.
#[derive(Default)]
struct Said {
    emitted: Mutex<Vec<TextEmission>>,
    observed: Mutex<Vec<trogonai_harness_output::session_event::SessionEvent>>,
}

impl Said {
    fn rendered(&self) -> String {
        self.join(|emission| match emission {
            TextEmission::AssistantRendered(text) => Some(text.clone()),
            _ => None,
        })
    }

    fn source(&self) -> String {
        self.join(|emission| match emission {
            TextEmission::AssistantSource(text) => Some(text.clone()),
            _ => None,
        })
    }

    fn operational(&self) -> String {
        self.join(|emission| match emission {
            TextEmission::Operational(text) => Some(text.clone()),
            _ => None,
        })
    }

    fn join(&self, pick: impl Fn(&TextEmission) -> Option<String>) -> String {
        self.emitted
            .lock()
            .expect("an unpoisoned log")
            .iter()
            .filter_map(pick)
            .collect()
    }
}

#[async_trait(?Send)]
impl TextEmitter for Said {
    async fn observe(&self, event: trogonai_harness_output::session_event::SessionEvent) {
        self.observed.lock().expect("an unpoisoned observation log").push(event);
    }

    async fn push_text(&self, emission: TextEmission) {
        self.emitted.lock().expect("an unpoisoned log").push(emission);
    }
}

/// Every row a stream opened.
#[derive(Default)]
struct Rows {
    events: Mutex<Vec<ToolLifecycleEvent>>,
}

impl ToolLifecycleSink for Rows {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        self.events.lock().expect("unpoisoned rows").push(event);
        Ok(())
    }
}

/// Every block a surface was asked to draw.
#[derive(Default)]
struct Blocks {
    tables: Mutex<Vec<TablePayload>>,
    code: Mutex<Vec<CodeBlockPayload>>,
    rules: Mutex<usize>,
}

#[async_trait]
impl SemanticPresentationSink for Blocks {
    async fn table(&self, table: TablePayload) {
        self.tables.lock().expect("unpoisoned blocks").push(table);
    }

    async fn code_block(&self, block: CodeBlockPayload) {
        self.code.lock().expect("unpoisoned blocks").push(block);
    }

    async fn thematic_rule(&self) {
        *self.rules.lock().expect("unpoisoned blocks") += 1;
    }
}

/// What a turn said it was getting on with, in the order it said it.
#[derive(Default)]
struct Progress {
    phases: Mutex<Vec<TurnPhase>>,
    tokens: Mutex<Vec<TurnTokens>>,
}

impl Progress {
    fn phases(&self) -> Vec<TurnPhase> {
        self.phases.lock().expect("unpoisoned progress").clone()
    }
}

#[async_trait]
impl TurnProgressSink for Progress {
    async fn phase(&self, update: TurnPhaseUpdate) {
        self.phases.lock().expect("unpoisoned progress").push(update.phase);
    }

    async fn token_update(&self, tokens: TurnTokens) {
        self.tokens.lock().expect("unpoisoned progress").push(tokens);
    }
}

/// Somewhere for one streamed answer to go.
struct Stage {
    text: Said,
    rows: Rows,
    blocks: Blocks,
    progress: Progress,
    registry: Registry,
    tracer: Tracer,
    clock: FixedClock,
}

impl Stage {
    fn new() -> Self {
        Self {
            text: Said::default(),
            rows: Rows::default(),
            blocks: Blocks::default(),
            progress: Progress::default(),
            registry: Registry::new(),
            tracer: Tracer::disabled(),
            clock: FixedClock::new(),
        }
    }

    fn plain(&self) -> StreamSurfaces<'_> {
        StreamSurfaces {
            text: &self.text,
            lifecycle: &self.rows,
            registry: &self.registry,
            tracer: &self.tracer,
            clock: &self.clock,
            progress: Some(&self.progress),
            semantic: None,
        }
    }

    fn drawing(&self) -> StreamSurfaces<'_> {
        StreamSurfaces {
            semantic: Some(&self.blocks),
            ..self.plain()
        }
    }

    fn stream(&self) -> StreamChunkContext<'_> {
        StreamChunkContext::new(self.plain(), TurnId::new(1))
    }
}

fn a_name(name: &str) -> ToolName {
    ToolName::new(name).expect("a name a tool could have")
}

#[test]
fn independently_accumulated_provider_totals_reach_observers_without_ui_progress() {
    let stage = Stage::new();
    let mut summary = TurnSummaryAccumulator::new(std::time::SystemTime::UNIX_EPOCH, "hello");
    summary.prepare_token_request();
    let update = summary.reconcile_token_request(
        trogonai_harness_types::ProviderUsage {
            input_tokens: Some(4),
            output_tokens: Some(5),
            ..trogonai_harness_types::ProviderUsage::default()
        },
        false,
    );
    let mut surfaces = stage.plain();
    surfaces.progress = None;
    let mut stream = StreamChunkContext::new(surfaces, TurnId::new(1));
    futures_executor::block_on(stream.publish_token_progress(update, summary.token_progress()));
    assert!(matches!(
        stage.text.observed.lock().unwrap().as_slice(),
        [trogonai_harness_output::session_event::SessionEvent::TokenUsage {
            tokens: TurnTokens {
                output: trogonai_harness_types::TokenCount::Exact(5),
                ..
            }
        }]
    ));
    assert!(stage.progress.tokens.lock().unwrap().is_empty());
}

#[test]
fn what_a_model_sent_reaches_the_surface_beside_what_a_person_reads() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.on_content_chunk("hello ").await;
        stream.on_content_chunk("world\n").await;
        stream.flush().await;
    });

    assert_eq!(stage.text.source(), "hello world\n");
    assert_eq!(stage.text.rendered(), "hello world\n");
}

#[test]
fn source_observers_receive_reasoning_and_phase_without_rendering_them_as_text() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.on_provider_admitted().await;
        stream.on_reasoning_chunk("private reasoning").await;
        stream.on_content_chunk("**answer**\n").await;
        stream.flush().await;
    });
    let events = stage.text.observed.lock().unwrap();
    assert!(matches!(
        events[0],
        SessionEvent::TurnPhase {
            phase: TurnPhase::Thinking,
            ..
        }
    ));
    assert_eq!(
        events[1],
        SessionEvent::ReasoningChunk {
            text: "private reasoning".into()
        }
    );
    assert!(matches!(
        events[2],
        SessionEvent::TurnPhase {
            phase: TurnPhase::Generating,
            ..
        }
    ));
    assert_eq!(events.len(), 3);
    assert_eq!(stage.text.source(), "**answer**\n");
    assert!(!stage.text.rendered().contains("private reasoning"));
}

#[test]
fn blank_space_before_the_first_word_is_not_drawn() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.on_content_chunk("\n\n  hello\n").await;
        stream.flush().await;
    });

    assert_eq!(stage.text.source(), "\n\n  hello\n");
    assert_eq!(stage.text.rendered(), "hello\n");
}

#[test]
fn an_answer_that_opens_indented_keeps_the_indent_that_makes_it_code() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.on_content_chunk("    let x = 1;\n").await;
        stream.flush().await;
    });

    assert!(stage.text.rendered().contains("let x = 1;"));
    assert_eq!(stage.text.source(), "    let x = 1;\n");
}

#[test]
fn a_retry_that_repeats_its_opening_shows_the_repeat_once() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.on_content_chunk("the first half").await;
        stream.begin_recovery_attempt();
        stream.on_content_chunk("the first half and the rest\n").await;
        stream.flush().await;
    });

    assert_eq!(stage.text.source(), "the first half and the rest\n");
    assert_eq!(stage.text.rendered(), "the first half and the rest\n");
}

#[test]
fn a_retry_that_says_something_else_shows_all_of_it() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.on_content_chunk("the first half").await;
        stream.begin_recovery_attempt();
        stream.on_content_chunk("something else\n").await;
        stream.flush().await;
    });

    assert_eq!(stage.text.source(), "the first halfsomething else\n");
}

#[test]
fn a_partial_answer_a_surface_already_shows_is_not_drawn_again() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.restore_recovery_source("half an answer", true).await;
        assert_eq!(stream.raw_text(), "half an answer");
    });

    assert_eq!(stage.text.source(), "");
    assert_eq!(stage.text.rendered(), "");
}

#[test]
fn a_partial_answer_a_surface_has_not_seen_is_drawn() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.restore_recovery_source("half an answer\n", false).await;
    });

    assert_eq!(stage.text.rendered(), "half an answer\n");
}

#[test]
fn a_restarted_turn_measures_its_repeat_against_what_was_restored() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.restore_recovery_source("half an answer", true).await;
        stream.begin_recovery_attempt();
        stream.on_content_chunk("half an answer and the rest\n").await;
        stream.flush().await;
    });

    assert_eq!(stage.text.rendered(), " and the rest\n");
}

#[test]
fn a_name_nothing_will_announce_still_says_the_turn_is_running() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.on_tool_start("q-call", &a_name("read_file"), None).await;
    });

    assert_eq!(stage.progress.phases(), vec![TurnPhase::Running]);
    assert!(stage.rows.events.lock().expect("unpoisoned").is_empty());
}

#[test]
fn a_turn_that_owes_a_look_says_nothing_about_anything_else() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream
            .on_required_vision_tool_start("q-call", &a_name("read_file"), None)
            .await;
        assert!(stream.saw_tool_start());
    });

    assert!(stage.progress.phases().is_empty());
    assert!(stage.rows.events.lock().expect("unpoisoned").is_empty());
}

#[test]
fn a_turn_that_owes_a_look_announces_the_look() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream
            .on_required_vision_tool_start("q-call", &a_name("vision"), None)
            .await;
        assert!(stream.saw_tool_start());
    });

    assert_eq!(stage.progress.phases(), vec![TurnPhase::Running]);
}

#[test]
fn a_named_call_is_remembered_without_being_announced() {
    let stage = Stage::new();
    let mut stream = stage.stream();
    assert!(!stream.saw_tool_start());
    stream.record_tool_start(&a_name("read_file"));
    assert!(stream.saw_tool_start());
    assert!(!stream.saw_provider_tool_start());
}

#[test]
fn text_landing_after_a_call_was_named_is_noticed() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.on_content_chunk("before\n").await;
        stream.flush().await;
        stream.record_tool_start(&a_name("read_file"));
        assert!(!stream.saw_visible_text_after_tool_start());
        stream.on_content_chunk("after\n").await;
        stream.flush().await;
        assert!(stream.saw_visible_text_after_tool_start());
    });
}

#[test]
fn the_first_thing_a_model_says_is_when_the_turn_started_answering() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        assert!(stream.first_model_output_at().is_none());
        stream.on_content_chunk("hello").await;
        assert!(stream.first_model_output_at().is_some());
    });
}

#[test]
fn a_table_goes_to_a_surface_that_can_draw_one() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = StreamChunkContext::new(stage.drawing(), TurnId::new(1));
        stream.on_content_chunk("| A | B |\n|---|---|\n| 1 | 2 |\n").await;
        stream.flush().await;
    });

    assert_eq!(stage.blocks.tables.lock().expect("unpoisoned").len(), 1);
    assert_eq!(stage.text.rendered(), "");
}

#[test]
fn a_rule_is_drawn_after_the_text_that_came_before_it() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = StreamChunkContext::new(stage.drawing(), TurnId::new(1));
        stream.on_content_chunk("before\n***\nafter\n").await;
        stream.flush().await;
    });

    assert_eq!(*stage.blocks.rules.lock().expect("unpoisoned"), 1);
    assert_eq!(stage.text.rendered(), "before\nafter\n");
    let order = stage.text.emitted.lock().expect("unpoisoned").clone();
    let first_rendered = order
        .iter()
        .find_map(|emission| match emission {
            TextEmission::AssistantRendered(text) => Some(text.clone()),
            _ => None,
        })
        .expect("something was drawn");
    assert_eq!(first_rendered, "before\n");
}

#[test]
fn a_surface_that_cannot_draw_a_table_is_shown_one() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream = stage.stream();
        stream.on_content_chunk("| A | B |\n|---|---|\n| 1 | 2 |\n").await;
        stream.flush().await;
    });

    assert!(stage.blocks.tables.lock().expect("unpoisoned").is_empty());
    assert!(stage.text.rendered().contains('1'));
}

#[test]
fn only_a_length_limited_answer_gets_a_notice() {
    struct Notices {
        said: Mutex<Vec<String>>,
    }

    #[async_trait(?Send)]
    impl NoticeSink for Notices {
        async fn push_system(&self, text: &str) {
            self.said.lock().expect("unpoisoned notices").push(text.to_owned());
        }
    }

    let notices = Notices {
        said: Mutex::new(Vec::new()),
    };
    futures_executor::block_on(async {
        emit_provider_length_notice(&notices, Disposition::Completed).await;
        assert!(notices.said.lock().expect("unpoisoned").is_empty());
        emit_provider_length_notice(&notices, Disposition::LengthLimited).await;
    });

    assert_eq!(
        notices.said.lock().expect("unpoisoned").as_slice(),
        [LENGTH_LIMIT_NOTICE.to_owned()]
    );
}

#[test]
fn a_length_limited_answer_nothing_streamed_is_shown_before_the_blocker() {
    let said = Said::default();
    let completion = ProviderCompletion {
        content: Some("half an answer".to_owned()),
        ..ProviderCompletion::default()
    };
    let rendered = futures_executor::block_on(finish_length_limited_tool_call_completion(&said, &completion, 0));

    assert_eq!(said.source(), "half an answer");
    assert_eq!(said.rendered(), "half an answer");
    assert_eq!(said.operational(), format!("\n\n{LENGTH_LIMIT_BLOCKER}\n"));
    assert_eq!(rendered, format!("half an answer\n\n{LENGTH_LIMIT_BLOCKER}"));
}

#[test]
fn a_length_limited_answer_already_streamed_is_not_shown_twice() {
    let said = Said::default();
    let completion = ProviderCompletion {
        content: Some("half an answer".to_owned()),
        ..ProviderCompletion::default()
    };
    let rendered = futures_executor::block_on(finish_length_limited_tool_call_completion(
        &said,
        &completion,
        "half an answer".len(),
    ));

    assert_eq!(said.source(), "");
    assert_eq!(said.operational(), format!("\n{LENGTH_LIMIT_BLOCKER}\n"));
    assert_eq!(rendered, format!("half an answer\n\n{LENGTH_LIMIT_BLOCKER}"));
}

#[test]
fn a_length_limited_answer_that_said_nothing_is_only_the_blocker() {
    let said = Said::default();
    let rendered = futures_executor::block_on(finish_length_limited_tool_call_completion(
        &said,
        &ProviderCompletion::default(),
        0,
    ));

    assert_eq!(said.source(), "");
    assert_eq!(said.operational(), format!("{LENGTH_LIMIT_BLOCKER}\n"));
    assert_eq!(rendered, LENGTH_LIMIT_BLOCKER);
}

#[test]
fn emphasis_a_plain_surface_cannot_draw_does_not_reach_it() {
    assert_eq!(
        normalize_assistant_text_for_display("  **bold** and `code`  \n\n"),
        "bold and code"
    );
}

#[test]
fn text_beyond_ascii_reaches_a_plain_surface_unchanged() {
    assert_eq!(
        normalize_assistant_text_for_display("`restock` \u{2014} caf\u{e9}, \u{4e2d}\u{6587}, \u{1f600}"),
        "restock \u{2014} caf\u{e9}, \u{4e2d}\u{6587}, \u{1f600}"
    );
}

#[test]
fn a_fenced_answer_is_remembered_as_the_model_wrote_it() {
    let fenced = "```\nlet x = 1;\n```";
    assert_eq!(history_text_for_completed_stream(fenced, "let x = 1;"), fenced);
    let tilde = "~~~rust\nlet x = 1;\n~~~";
    assert_eq!(history_text_for_completed_stream(tilde, "let x = 1;"), tilde);
    assert_eq!(history_text_for_completed_stream(" **Hello** ", "Hello"), "Hello");
}

#[test]
fn a_dim_footnote_block_does_not_add_a_third_blank_line() {
    assert!(begins_footnote_projection("\n\u{1b}[2m[1] body"));
    assert!(!begins_footnote_projection("\nordinary"));
}

#[test]
fn only_a_leading_tab_or_four_spaces_makes_the_first_line_code() {
    assert!(has_response_leading_indented_code_prefix("\t"));
    assert!(has_response_leading_indented_code_prefix("    "));
    assert!(!has_response_leading_indented_code_prefix("   "));
    assert!(!has_response_leading_indented_code_prefix(""));
}

#[test]
fn a_turn_the_model_said_nothing_in_says_it_is_done() {
    let answer = FinalAnswer::of("   \n ");

    assert!(!answer.spoke());
    assert_eq!(answer.rendered(), "Done.");
    assert_eq!(answer.history(), "Done.");
}

#[test]
fn a_turn_the_model_spoke_in_says_what_the_model_said() {
    let answer = FinalAnswer::of("here is what I found");

    assert!(answer.spoke());
    assert_eq!(answer.rendered(), "here is what I found");
    assert_eq!(answer.history(), "here is what I found");
}

#[test]
fn an_answer_that_flattens_away_to_nothing_still_says_something() {
    let answer = FinalAnswer::of("***");

    assert!(answer.spoke());
    assert_eq!(answer.rendered(), "Done.");
}

#[test]
fn an_answer_holding_a_fenced_block_is_remembered_as_it_was_written() {
    let answer = FinalAnswer::of("look:\n```\nlet x = 1;\n```\n");

    assert!(answer.spoke());
    assert_eq!(answer.history(), "look:\n```\nlet x = 1;\n```\n");
    assert_ne!(answer.rendered(), answer.history());
}

#[test]
fn interruption_source_keeps_the_prior_preview_until_a_valid_replacement() {
    let prior = "The accepted English preview.";
    let replacement = "The valid English replacement.";
    let rejected = "我会先检查锁文件和依赖清单。";
    let cases = [
        (prior, rejected, prior, ""),
        ("", rejected, "", ""),
        (prior, "", prior, ""),
        (prior, replacement, replacement, replacement),
    ];

    for (prior, candidate, interruption, accepted) in cases {
        let stage = Stage::new();
        futures_executor::block_on(async {
            let mut stream =
                StreamChunkContext::new(stage.plain(), TurnId::new(1)).expecting_response_language(Script::Latin);
            stream.restore_recovery_source(prior, true).await;
            stream.begin_recovery_attempt();
            stream.on_content_chunk(candidate).await;
            assert_eq!(stream.interruption_source_or(""), interruption);
            assert_eq!(stream.accepted_source(), accepted);
        });
    }
}

#[test]
fn a_staged_answer_in_the_expected_script_is_shown_once_accepted() {
    let stage = Stage::new();
    futures_executor::block_on(async {
        let mut stream =
            StreamChunkContext::new(stage.plain(), TurnId::new(1)).expecting_response_language(Script::Latin);
        stream.on_content_chunk("I will inspect the lockfile next.").await;
        stream.flush().await;
    });

    assert_eq!(stage.text.source(), "I will inspect the lockfile next.");
    assert!(
        stage
            .text
            .emitted
            .lock()
            .expect("unpoisoned")
            .contains(&TextEmission::AssistantStarted)
    );
}
#[test]
fn premium_serving_notices_distinguish_evidence_from_intent() {
    struct Notices {
        said: Mutex<Vec<String>>,
    }
    #[async_trait(?Send)]
    impl NoticeSink for Notices {
        async fn push_system(&self, text: &str) {
            self.said.lock().unwrap().push(text.to_owned());
        }
    }
    let notices = Notices {
        said: Mutex::new(Vec::new()),
    };
    futures_executor::block_on(async {
        emit_premium_serving_notice(&notices, ServiceTierPreference::Off, None).await;
        assert!(notices.said.lock().unwrap().is_empty());
        emit_premium_serving_notice(&notices, ServiceTierPreference::Ultrafast, None).await;
        emit_premium_serving_notice(
            &notices,
            ServiceTierPreference::Ultrafast,
            Some(ServedServiceTier::Standard),
        )
        .await;
        emit_premium_serving_notice(
            &notices,
            ServiceTierPreference::Ultrafast,
            Some(ServedServiceTier::Ultrafast),
        )
        .await;
    });
    let said = notices.said.lock().unwrap();
    assert!(said[0].contains("did not confirm"));
    assert!(said[1].contains("different service tier"));
    assert!(said[2].contains("serving confirmed"));
}
