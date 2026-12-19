//! What has to be remembered between one chunk of a model's answer and the next.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;

use async_trait::async_trait;
use trogonai_harness_contracts::StreamEvent;
use trogonai_harness_contracts::provider::VisionMode;
use trogonai_harness_contracts::response_language::{self, Script};
use trogonai_harness_host::Clock;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_text::markdown_payload::{
    CodeBlockCompletion, CodeBlockPayload, MarkdownCompletions, SinkFailureError, TableCompletion, TablePayload,
    ThematicRuleCompletion,
};
use trogonai_harness_text::markdown_stream::MarkdownProcessor;
use trogonai_harness_text::sanitize_assistant_text;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::completion::{Disposition, ProviderCompletion};
use trogonai_harness_types::{
    StepId, ToolName, ToolPresentationGroupId, TurnId, TurnPhase, TurnPhaseUpdate, TurnTokens,
};

use crate::checkpoint::StreamProgress;
use crate::gateway_step::StreamObserver;
use crate::recovery::{ContinuationProbeOutcome, exact_continuation_overlap, probe_continuation_extension};
use crate::runtime_deps::{NoticeSink, PendingAnswer, TextEmission, TextEmitter};
use crate::telemetry::{TokenProgressUpdate, TurnSummaryAccumulator};
use crate::tool_presentation::{
    ProvisionalRow, ProvisionalToolStatuses, StartPreflight, ToolLifecycleSink,
    stream_start_may_have_executed_at_provider,
};
use crate::turn_call_ids::TurnCallIds;

use crate::constants::{
    AGENT_TRACE_SCOPE, FOOTNOTE_PROJECTION_PREFIX, LENGTH_LIMIT_BLOCKER, LENGTH_LIMIT_NOTICE, NOTHING_TO_SAY,
    RESPONSE_LANGUAGE_INITIAL_PROBE_BYTES, RESPONSE_LANGUAGE_PROBE_LIMIT_BYTES, TRIMMED, VISION_TOOL_NAME,
};
use trogonai_harness_types::service_tier::PremiumServingStatus;

/// A surface that can draw a finished block as something other than text.
///
/// A surface with a real table widget wants the table, not a rendering of one, and the same for
/// a code block and a rule.
///
/// Drawing is the surface's business: a block that could not be drawn is not a reason to
/// abandon an answer that has already been received.
#[async_trait]
pub trait SemanticPresentationSink: Send + Sync {
    /// Draws a finished table.
    async fn table(&self, table: TablePayload);

    /// Draws a finished code block.
    async fn code_block(&self, block: CodeBlockPayload);

    /// Draws a thematic break.
    async fn thematic_rule(&self);
}

/// Where the stream says how a turn is coming along.
#[async_trait]
pub trait TurnProgressSink: Send + Sync {
    /// Says what kind of work the turn moved on to.
    async fn phase(&self, update: TurnPhaseUpdate);

    /// Says how many tokens the turn has spent so far.
    async fn token_update(&self, tokens: TurnTokens);
}

/// Everywhere a streamed answer goes.
pub struct StreamSurfaces<'surface> {
    /// Where the text goes.
    pub text: &'surface dyn TextEmitter,
    /// Where tool rows go.
    pub lifecycle: &'surface dyn ToolLifecycleSink,
    /// The tools, which decide whether a name gets a row before it is admitted.
    pub registry: &'surface Registry,
    /// Where what the stream had to drop is written down.
    pub tracer: &'surface Tracer,
    /// What time it is, for the first-output mark a turn is timed from.
    pub clock: &'surface dyn Clock,
    /// Where turn progress goes, when anybody is watching.
    pub progress: Option<&'surface dyn TurnProgressSink>,
    /// Where finished blocks go, when the surface can draw them.
    pub semantic: Option<&'surface dyn SemanticPresentationSink>,
}

/// A finished block, or the text that came before one.
///
/// The renderer hands blocks over from inside itself, where nothing can be awaited.
enum SemanticDelivery {
    /// Text the renderer had written when the block arrived.
    Text(String),
    /// A finished table.
    Table(TablePayload),
    /// A finished code block.
    CodeBlock(CodeBlockPayload),
    /// A thematic break.
    ThematicRule,
}

/// What the renderer has finished, in the order it finished it.
type Spool = Rc<RefCell<Vec<SemanticDelivery>>>;

/// One of the three completions, all writing into the same spool.
///
/// The renderer takes the three separately, so they cannot be one value that
/// three borrows point at. They share the spool instead, which is what keeps a
/// table finished before a rule from being delivered after it.
struct SpoolHandle(Spool);

impl SpoolHandle {
    /// Takes whatever the renderer has written so far, keeping it in order.
    fn take_pending(&self, out: &mut String) {
        if out.is_empty() {
            return;
        }
        self.0.borrow_mut().push(SemanticDelivery::Text(std::mem::take(out)));
    }
}

impl TableCompletion for SpoolHandle {
    fn deliver(&mut self, table: TablePayload, out: &mut String) -> Result<(), SinkFailureError> {
        self.take_pending(out);
        self.0.borrow_mut().push(SemanticDelivery::Table(table));
        Ok(())
    }
}

impl CodeBlockCompletion for SpoolHandle {
    fn deliver(&mut self, block: CodeBlockPayload, out: &mut String) -> Result<(), SinkFailureError> {
        self.take_pending(out);
        self.0.borrow_mut().push(SemanticDelivery::CodeBlock(block));
        Ok(())
    }
}

impl ThematicRuleCompletion for SpoolHandle {
    fn deliver(&mut self, out: &mut String) -> Result<(), SinkFailureError> {
        self.take_pending(out);
        self.0.borrow_mut().push(SemanticDelivery::ThematicRule);
        Ok(())
    }
}

/// What one streamed answer has said so far.
pub struct StreamChunkContext<'surface> {
    /// Everywhere it goes.
    surfaces: StreamSurfaces<'surface>,
    /// What the turn is counting, when it is counting.
    token_progress: Option<&'surface mut TurnSummaryAccumulator>,
    /// Whether every content chunk is flushed as it lands.
    flush_per_content_chunk: bool,
    /// The turn.
    turn_id: TurnId,
    /// The step within it.
    step_id: StepId,
    /// Whether anything the person can see has been shown.
    saw_visible_text: bool,
    /// Whether the model has begun naming a call.
    saw_tool_start: bool,
    /// Whether one of those calls may already have run at the provider.
    saw_provider_tool_start: bool,
    /// Whether anything visible arrived after the first call was named.
    saw_visible_text_after_tool_start: bool,
    /// Whether the last thing shown ended a line.
    last_byte_was_newline: bool,
    /// How many blank lines the end of the last thing shown amounts to.
    trailing_newline_count: u8,
    /// When the model first said anything.
    first_model_output_at: Option<SystemTime>,
    /// Where the Markdown renderer has got to.
    markdown: MarkdownProcessor,
    /// Everything the model has sent, before rendering.
    raw_text: String,
    /// Every streamed byte, including reasoning and tool-input chunks.
    streamed_output_bytes: usize,
    /// Bytes held back while a restarted turn's repeat is being measured.
    continuation_pending: String,
    /// How much of `raw_text` the restart could be repeating.
    continuation_prefix_len: usize,
    /// How many byte comparisons the repeat search may still make.
    continuation_probe_remaining: usize,
    /// Whether the repeat has been measured.
    continuation_resolved: bool,
    /// The blank space before the first visible byte of the answer.
    initial_line_prefix: String,
    /// The rows opened on names the model was still streaming.
    provisional_statuses: ProvisionalToolStatuses,
    /// The phase last published, so the same answer is not sent twice.
    published_phase: Option<TurnPhase>,
    /// What a dropped attempt had already sent, kept for recovery evidence.
    interrupted_source: String,
    /// Whether the surface has been told a fresh answer is starting.
    response_started: bool,
    /// The script a staged answer is checked against, when one is expected.
    response_language_expected: Option<Script>,
    /// Whether a staged answer has passed the script check.
    response_language_accepted: bool,
    /// Whether staging waits for the whole answer before probing.
    response_language_hold_until_completion: bool,
    /// How many bytes must arrive before the next script probe runs.
    response_language_next_probe_bytes: usize,
}

impl<'surface> StreamChunkContext<'surface> {
    /// A stream that has seen nothing yet.
    #[must_use]
    pub fn new(surfaces: StreamSurfaces<'surface>, turn_id: TurnId) -> Self {
        Self {
            surfaces,
            token_progress: None,
            flush_per_content_chunk: false,
            turn_id,
            step_id: StepId::new(0),
            saw_visible_text: false,
            saw_tool_start: false,
            saw_provider_tool_start: false,
            saw_visible_text_after_tool_start: false,
            last_byte_was_newline: false,
            trailing_newline_count: 0,
            first_model_output_at: None,
            markdown: MarkdownProcessor::default(),
            raw_text: String::new(),
            streamed_output_bytes: 0,
            continuation_pending: String::new(),
            continuation_prefix_len: 0,
            continuation_probe_remaining: 0,
            continuation_resolved: true,
            initial_line_prefix: String::new(),
            provisional_statuses: ProvisionalToolStatuses::new(),
            published_phase: None,
            interrupted_source: String::new(),
            response_started: false,
            response_language_expected: None,
            response_language_accepted: false,
            response_language_hold_until_completion: false,
            response_language_next_probe_bytes: RESPONSE_LANGUAGE_INITIAL_PROBE_BYTES,
        }
    }

    /// Checks a streamed answer against one script before showing it.
    #[must_use]
    pub fn expecting_response_language(mut self, script: Script) -> Self {
        self.response_language_expected = Some(script);
        self
    }

    /// Draws rows against this step.
    #[must_use]
    pub fn at_step(mut self, step_id: StepId) -> Self {
        self.step_id = step_id;
        self
    }

    /// Everything the model has sent, before rendering.
    #[must_use]
    pub fn raw_text(&self) -> &str {
        &self.raw_text
    }

    /// Whether anything the person can see has been shown.
    #[must_use]
    pub const fn saw_visible_text(&self) -> bool {
        self.saw_visible_text
    }

    /// Whether the model began naming a call.
    #[must_use]
    pub const fn saw_tool_start(&self) -> bool {
        self.saw_tool_start
    }

    /// Whether a named call may already have run at the provider.
    #[must_use]
    pub const fn saw_provider_tool_start(&self) -> bool {
        self.saw_provider_tool_start
    }

    /// Whether anything visible arrived after the first call was named.
    #[must_use]
    pub const fn saw_visible_text_after_tool_start(&self) -> bool {
        self.saw_visible_text_after_tool_start
    }

    /// When the model first said anything.
    #[must_use]
    pub const fn first_model_output_at(&self) -> Option<SystemTime> {
        self.first_model_output_at
    }

    /// How far this stream got, in the terms recovery weighs.
    #[must_use]
    pub const fn progress(&self) -> StreamProgress {
        StreamProgress {
            text_bytes: self.raw_text.len(),
            attempt_text_bytes: self.raw_text.len().saturating_sub(self.continuation_prefix_len),
            saw_tool_start: self.saw_tool_start,
            saw_provider_tool_start: self.saw_provider_tool_start,
        }
    }

    /// The rows opened on names the model was still streaming.
    pub const fn provisional_statuses_mut(&mut self) -> &mut ProvisionalToolStatuses {
        &mut self.provisional_statuses
    }

    /// Tells the surface a fresh assistant answer is starting.
    pub async fn start_response(&mut self) {
        if self.response_started {
            return;
        }
        self.surfaces.text.push_text(TextEmission::AssistantStarted).await;
        self.response_started = true;
    }

    /// What has been accepted so far, empty while script staging is open.
    #[must_use]
    pub fn accepted_source(&self) -> &str {
        if self.response_language_staging() {
            ""
        } else {
            &self.raw_text
        }
    }

    /// What recovery should treat as the interrupted preview.
    #[must_use]
    pub fn interruption_source_or<'a>(&'a self, fallback: &'a str) -> &'a str {
        if !self.response_language_staging() {
            if !self.raw_text.is_empty() {
                return &self.raw_text;
            }
            if !fallback.is_empty() {
                return fallback;
            }
            return &self.interrupted_source;
        }
        let candidate = if !self.raw_text.is_empty() {
            self.raw_text.as_str()
        } else {
            fallback
        };
        if candidate.is_empty() {
            return &self.interrupted_source;
        }
        let actual = response_language::evidence(candidate).script;
        if actual == self.response_language_expected {
            candidate
        } else {
            &self.interrupted_source
        }
    }

    /// Shows a staged answer once its script matches expectation.
    pub async fn accept_staged_response_language(&mut self) {
        if !self.response_language_staging() {
            return;
        }
        self.response_language_accepted = true;
        let staged = self.raw_text.clone();
        self.publish_assistant_chunk_resolved(&staged).await;
    }

    /// Drops a staged answer whose script did not match.
    pub fn drop_staged_response_language_candidate(&mut self) {
        if !self.response_language_staging() {
            return;
        }
        if !self.raw_text.is_empty() {
            trace_log!(
                self.surfaces.tracer,
                AGENT_TRACE_SCOPE,
                "dropping rejected response language candidate bytes={}",
                self.raw_text.len()
            );
        }
        self.raw_text.clear();
        self.initial_line_prefix.clear();
        self.saw_visible_text = false;
        self.last_byte_was_newline = false;
        self.trailing_newline_count = 0;
        self.response_language_next_probe_bytes = RESPONSE_LANGUAGE_INITIAL_PROBE_BYTES;
    }

    /// Whether an answer is held back until its script is checked.
    const fn response_language_staging(&self) -> bool {
        self.response_language_expected.is_some() && !self.response_language_accepted
    }

    /// Notes that the model has said something, if this is the first of it.
    fn mark_model_output(&mut self) {
        if self.first_model_output_at.is_none() {
            self.first_model_output_at = Some(self.surfaces.clock.now());
        }
    }

    /// Remembers how the last thing shown ended.
    fn record_text_output(&mut self, text: &str) {
        if !text.is_empty() && self.saw_tool_start {
            self.saw_visible_text_after_tool_start = true;
        }
        let trailing = text.bytes().rev().take_while(|byte| *byte == b'\n').count();
        if trailing == 0 {
            self.last_byte_was_newline = false;
            self.trailing_newline_count = 0;
            return;
        }

        self.last_byte_was_newline = true;
        let bounded = u8::try_from(trailing.min(2)).unwrap_or(2);
        self.trailing_newline_count = if trailing == text.len() {
            self.trailing_newline_count.saturating_add(bounded).min(2)
        } else {
            bounded
        };
    }

    /// Remembers that a block was drawn, which ends a line without writing one.
    fn record_semantic_boundary(&mut self) {
        if self.saw_tool_start {
            self.saw_visible_text_after_tool_start = true;
        }
        self.last_byte_was_newline = true;
        self.trailing_newline_count = 1;
    }

    /// Starts an attempt that may repeat what the last one already said.
    pub fn begin_recovery_attempt(&mut self) {
        if self.response_language_staging() {
            self.drop_staged_response_language_candidate();
        }
        if self.response_language_expected.is_some() && !self.raw_text.is_empty() {
            self.interrupted_source = std::mem::take(&mut self.raw_text);
        }
        self.continuation_pending.clear();
        self.continuation_prefix_len = self.raw_text.len();
        self.continuation_probe_remaining = self.continuation_prefix_len;
        self.continuation_resolved = self.continuation_prefix_len == 0;
        self.response_language_accepted = false;
        self.response_language_next_probe_bytes = RESPONSE_LANGUAGE_INITIAL_PROBE_BYTES;
        self.response_started = false;
        self.saw_tool_start = false;
        self.saw_provider_tool_start = false;
        self.saw_visible_text_after_tool_start = false;
        self.first_model_output_at = None;
        self.streamed_output_bytes = 0;
        self.published_phase = None;
    }

    /// How many bytes the provider stream has emitted on this attempt.
    #[must_use]
    pub const fn streamed_output_bytes(&self) -> usize {
        self.streamed_output_bytes
    }

    /// Restores what a dropped attempt had already sent.
    ///
    /// The next attempt is then measured against these same raw bytes and has
    /// its repeated opening suppressed. A surface already showing the partial
    /// answer takes the presentation state without being sent it a second time.
    pub async fn restore_recovery_source(&mut self, source: &str, already_presented: bool) {
        if source.is_empty() {
            return;
        }
        if already_presented {
            self.restore_presented_recovery_source(source).await;
            return;
        }
        self.stream_chunk(source).await;
        self.flush().await;
        let _ = self.markdown.restore_presented_prefix(source);
    }

    /// Restores a partial answer the surface is already showing.
    async fn restore_presented_recovery_source(&mut self, source: &str) {
        self.raw_text.push_str(source);

        if self.absorb_initial_prefix(source).is_none() {
            self.initial_line_prefix.clear();
            return;
        }
        self.saw_visible_text = true;
        self.response_language_accepted = true;

        self.initial_line_prefix.clear();
        let _ = self.markdown.restore_presented_prefix(source);
        self.record_text_output(source);
    }

    /// Walks the blank space an answer opens with, remembering the last line of
    /// it, and answers where the first visible byte is.
    fn absorb_initial_prefix(&mut self, text: &str) -> Option<usize> {
        for (index, byte) in text.bytes().enumerate() {
            if !is_trimmed_assistant_prefix_byte(byte) {
                return Some(index);
            }
            match byte {
                b' ' | b'\t' => self.initial_line_prefix.push(char::from(byte)),
                b'\n' => self.initial_line_prefix.clear(),
                _ => {}
            }
        }
        None
    }

    /// Takes the next piece of the answer.
    pub async fn on_content_chunk(&mut self, chunk: &str) {
        self.mark_model_output();
        self.streamed_output_bytes += chunk.len();
        self.publish_turn_phase(TurnPhase::Generating).await;
        if let Some(progress) = self.token_progress.as_deref_mut() {
            let update = progress.consume_content(chunk);
            self.push_token_progress_update(update).await;
        }
        self.stream_chunk(chunk).await;
        if self.flush_per_content_chunk {
            self.flush().await;
        }
    }

    /// Publishes the thinking phase once a provider request is admitted.
    pub async fn on_provider_admitted(&mut self) {
        self.publish_turn_phase(TurnPhase::Thinking).await;
    }

    /// Takes the next piece of the model's reasoning, which is only counted.
    pub async fn on_reasoning_chunk(&mut self, chunk: &str) {
        self.surfaces
            .text
            .observe(trogonai_harness_output::session_event::SessionEvent::ReasoningChunk { text: chunk.to_owned() })
            .await;
        self.mark_model_output();
        self.streamed_output_bytes += chunk.len();
        self.publish_turn_phase(TurnPhase::Thinking).await;
        if let Some(progress) = self.token_progress.as_deref_mut() {
            let update = progress.consume_reasoning(chunk);
            self.push_token_progress_update(update).await;
        }
    }

    /// Takes the next piece of a call's arguments, which is only counted.
    pub async fn on_tool_input_chunk(&mut self, chunk: &str) {
        self.streamed_output_bytes += chunk.len();
        self.publish_turn_phase(TurnPhase::Running).await;
        if let Some(progress) = self.token_progress.as_deref_mut() {
            let update = progress.consume_tool_input(chunk);
            self.push_token_progress_update(update).await;
        }
    }

    /// Says how many tokens the turn has spent, when that has changed.
    ///
    /// An observation the accumulator calls invalid is dropped: the counts
    /// arrived out of order, and a number that went backwards is worse to show
    /// than one that has not moved.
    pub async fn push_token_progress_update(&mut self, update: TokenProgressUpdate) {
        let Some(progress) = self.token_progress.as_deref() else {
            return;
        };
        self.publish_token_progress(update, progress.token_progress()).await;
    }

    /// Publishes totals from the turn's independently owned accumulator.
    pub async fn publish_token_progress(&mut self, update: TokenProgressUpdate, tokens: TurnTokens) {
        match update {
            TokenProgressUpdate::Unchanged => return,
            TokenProgressUpdate::Invalid => {
                trace_log!(
                    self.surfaces.tracer,
                    AGENT_TRACE_SCOPE,
                    "token progress observation ignored reason=invalid_sequence"
                );
                return;
            }
            TokenProgressUpdate::Changed => {}
        }
        self.surfaces
            .text
            .observe(trogonai_harness_output::session_event::SessionEvent::TokenUsage { tokens })
            .await;
        if let Some(sink) = self.surfaces.progress {
            sink.token_update(tokens).await;
        }
    }

    /// Tells the shell what kind of work the turn moved on to.
    ///
    /// Republishing a phase the surface already holds would cost a queue slot
    /// per chunk, so a phase is sent once and then only when it changes.
    async fn publish_turn_phase(&mut self, phase: TurnPhase) {
        if self.published_phase == Some(phase) {
            return;
        }
        self.surfaces
            .text
            .observe(trogonai_harness_output::session_event::SessionEvent::TurnPhase {
                step_id: self.step_id,
                phase,
            })
            .await;
        if let Some(sink) = self.surfaces.progress {
            sink.phase(TurnPhaseUpdate {
                turn_id: self.turn_id,
                step_id: self.step_id,
                phase,
            })
            .await;
        }
        self.published_phase = Some(phase);
    }

    /// Takes the moment the model names a call.
    pub async fn on_tool_start(&mut self, tool_id: &str, tool_name: &ToolName, label_value: Option<&str>) {
        let first_tool_in_step = !self.saw_tool_start;
        self.record_tool_start(tool_name);
        let Some(preflight) = ProvisionalToolStatuses::preflight(self.surfaces.registry, tool_name.as_str()) else {
            self.publish_turn_phase(TurnPhase::Running).await;
            return;
        };
        self.mark_model_output();
        self.flush().await;
        if self.saw_visible_text && !self.last_byte_was_newline {
            self.surfaces
                .text
                .push_text(TextEmission::AssistantRendered("\n".to_owned()))
                .await;
            self.record_text_output("\n");
        }
        if first_tool_in_step && self.saw_visible_text && self.turn_id.get() != 0 && self.step_id.get() != 0 {
            self.provisional_statuses
                .draw_in(Some(ToolPresentationGroupId::new(self.turn_id, self.step_id)));
        }
        match preflight {
            // Published last: the flush above can push the answer's trailing
            // newline, and any text landing after the notice reopens the row
            // the answer was drawn in.
            StartPreflight::Ineligible => self.publish_turn_phase(TurnPhase::Running).await,
            StartPreflight::Eligible {
                action_label,
                activity_kind,
            } => {
                let _ = self.provisional_statuses.publish(
                    self.surfaces.lifecycle,
                    self.surfaces.tracer,
                    self.turn_id,
                    ProvisionalRow {
                        tool_id,
                        tool_name,
                        activity_kind,
                        action_label: &action_label,
                        label_value,
                    },
                );
            }
        }
    }

    /// Takes the moment the model names a call in a turn that owes a look.
    ///
    /// A turn the runtime told to look at an image is not a turn a person asked
    /// a question in, so only the look itself is drawn. Anything else the model
    /// names is noted, because the step still has to know a call was started,
    /// but it is never announced under a row of its own.
    pub async fn on_required_vision_tool_start(
        &mut self,
        tool_id: &str,
        tool_name: &ToolName,
        label_value: Option<&str>,
    ) {
        if tool_name.as_str() != VISION_TOOL_NAME {
            self.record_tool_start(tool_name);
            return;
        }
        self.on_tool_start(tool_id, tool_name, label_value).await;
    }

    /// Notes that the model named a call, without saying anything about it.
    pub fn record_tool_start(&mut self, tool_name: &ToolName) {
        self.saw_tool_start = true;
        if stream_start_may_have_executed_at_provider(self.surfaces.registry, tool_name.as_str()) {
            self.saw_provider_tool_start = true;
        }
    }

    /// Takes a chunk, holding it back while a repeated opening is measured.
    async fn stream_chunk(&mut self, chunk: &str) {
        if self.response_language_staging() {
            self.stream_chunk_staging(chunk).await;
            return;
        }
        if self.continuation_resolved {
            self.stream_chunk_resolved(chunk).await;
            return;
        }
        self.continuation_pending.push_str(chunk);
        let Some(overlap) = self.continuation_overlap_if_resolved() else {
            return;
        };
        self.stream_novel_from_pending(overlap).await;
    }

    /// Accumulates a staged chunk and probes its script when enough has arrived.
    async fn stream_chunk_staging(&mut self, chunk: &str) {
        self.raw_text.push_str(chunk);
        if self.response_language_hold_until_completion {
            return;
        }
        if self.raw_text.len() < self.response_language_next_probe_bytes {
            return;
        }
        let prefix_len = self.raw_text.len().min(RESPONSE_LANGUAGE_PROBE_LIMIT_BYTES);
        let prefix = &self.raw_text[..prefix_len];
        if response_language::evidence(prefix).script == self.response_language_expected {
            self.accept_staged_response_language().await;
        } else if prefix_len == RESPONSE_LANGUAGE_PROBE_LIMIT_BYTES {
            self.response_language_next_probe_bytes = usize::MAX;
        } else {
            self.response_language_next_probe_bytes = self
                .raw_text
                .len()
                .saturating_add(1)
                .max(self.raw_text.len().saturating_mul(2))
                .min(RESPONSE_LANGUAGE_PROBE_LIMIT_BYTES);
        }
    }

    /// Shows whatever of the held-back bytes was not a repeat.
    async fn stream_novel_from_pending(&mut self, overlap: usize) {
        let pending = std::mem::take(&mut self.continuation_pending);
        self.stream_chunk_resolved(&pending[overlap..]).await;
    }

    /// Renders a chunk that is known not to be a repeat, and shows it.
    async fn stream_chunk_resolved(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.raw_text.push_str(chunk);
        self.publish_assistant_chunk_resolved(chunk).await;
    }

    /// Shows one chunk of an answer whose script has already been accepted.
    async fn publish_assistant_chunk_resolved(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.start_response().await;
        self.surfaces
            .text
            .push_text(TextEmission::AssistantSource(chunk.to_owned()))
            .await;

        let mut start = 0;
        let mut initial_prefix_to_emit = None;
        let mut clear_initial_line_prefix = false;
        if !self.saw_visible_text {
            let Some(visible_at) = self.absorb_initial_prefix(chunk) else {
                return;
            };
            start = visible_at;
            if has_response_leading_indented_code_prefix(&self.initial_line_prefix) {
                initial_prefix_to_emit = Some(self.initial_line_prefix.clone());
            }
            self.saw_visible_text = true;
            clear_initial_line_prefix = true;
        }

        let mut out = String::new();
        let mut deliveries = Vec::new();
        if let Some(prefix) = initial_prefix_to_emit {
            deliveries.append(&mut self.render_push(&prefix, &mut out));
        }
        deliveries.append(&mut self.render_push(&chunk[start..], &mut out));

        if clear_initial_line_prefix {
            self.initial_line_prefix.clear();
        }
        self.deliver_spooled(deliveries).await;
        if out.is_empty() {
            return;
        }
        self.surfaces
            .text
            .push_text(TextEmission::AssistantRendered(out.clone()))
            .await;
        self.record_text_output(&out);
    }

    /// Closes every open block and shows whatever was still being held.
    pub async fn flush(&mut self) {
        if self.response_language_staging() {
            return;
        }
        if !self.continuation_resolved {
            let overlap = self.resolve_continuation_overlap();
            self.stream_novel_from_pending(overlap).await;
        }
        self.initial_line_prefix.clear();

        let mut out = String::new();
        let deliveries = self.render_flush(&mut out);
        self.deliver_spooled(deliveries).await;
        if out.is_empty() {
            return;
        }
        let text = if self.trailing_newline_count >= 2 && begins_footnote_projection(&out) {
            out[1..].to_owned()
        } else {
            out
        };
        self.surfaces
            .text
            .push_text(TextEmission::AssistantRendered(text.clone()))
            .await;
        self.record_text_output(&text);
    }

    /// Renders more of the answer, spooling any block the surface can draw.
    fn render_push(&mut self, input: &str, out: &mut String) -> Vec<SemanticDelivery> {
        if self.surfaces.semantic.is_none() {
            let _ = self.markdown.push(input, out);
            return Vec::new();
        }
        let spool = Spool::default();
        {
            let mut table = SpoolHandle(Rc::clone(&spool));
            let mut code = SpoolHandle(Rc::clone(&spool));
            let mut rule = SpoolHandle(Rc::clone(&spool));
            let mut completions = MarkdownCompletions {
                table: Some(&mut table),
                code: Some(&mut code),
                thematic_rule: Some(&mut rule),
            };
            let _ = self.markdown.push_with_completions(input, out, &mut completions);
        }
        take_spool(spool)
    }

    /// Closes every open block, spooling any the surface can draw.
    fn render_flush(&mut self, out: &mut String) -> Vec<SemanticDelivery> {
        if self.surfaces.semantic.is_none() {
            let _ = self.markdown.flush(out);
            return Vec::new();
        }
        let spool = Spool::default();
        {
            let mut table = SpoolHandle(Rc::clone(&spool));
            let mut code = SpoolHandle(Rc::clone(&spool));
            let mut rule = SpoolHandle(Rc::clone(&spool));
            let mut completions = MarkdownCompletions {
                table: Some(&mut table),
                code: Some(&mut code),
                thematic_rule: Some(&mut rule),
            };
            let _ = self.markdown.flush_with_completions(out, &mut completions);
        }
        take_spool(spool)
    }

    /// Hands the surface every block the renderer finished, in order.
    async fn deliver_spooled(&mut self, deliveries: Vec<SemanticDelivery>) {
        for delivery in deliveries {
            match delivery {
                SemanticDelivery::Text(text) => {
                    self.surfaces
                        .text
                        .push_text(TextEmission::AssistantRendered(text.clone()))
                        .await;
                    self.record_text_output(&text);
                }
                SemanticDelivery::Table(table) => {
                    if let Some(sink) = self.surfaces.semantic {
                        sink.table(table).await;
                    }
                    self.record_semantic_boundary();
                }
                SemanticDelivery::CodeBlock(block) => {
                    if let Some(sink) = self.surfaces.semantic {
                        sink.code_block(block).await;
                    }
                    self.record_semantic_boundary();
                }
                SemanticDelivery::ThematicRule => {
                    if let Some(sink) = self.surfaces.semantic {
                        sink.thematic_rule().await;
                    }
                    self.record_semantic_boundary();
                }
            }
        }
    }

    /// How much of what has arrived repeats what the last attempt sent.
    ///
    /// Answers nothing while more bytes could still lengthen the repeat, which
    /// is what holds a chunk back rather than showing an opening twice.
    fn continuation_overlap_if_resolved(&mut self) -> Option<usize> {
        let existing = &self.raw_text.as_bytes()[..self.continuation_prefix_len];
        let incoming = self.continuation_pending.as_bytes();
        let probe = probe_continuation_extension(existing, incoming, self.continuation_probe_remaining);
        self.continuation_probe_remaining = self.continuation_probe_remaining.saturating_sub(probe.comparisons);
        match probe.outcome {
            ContinuationProbeOutcome::MayExtend | ContinuationProbeOutcome::BudgetExhausted => None,
            ContinuationProbeOutcome::CannotExtend => Some(self.resolve_continuation_overlap()),
        }
    }

    /// How much of what has arrived repeats what the last attempt sent, with
    /// no more waiting.
    ///
    /// A final chunk takes this, because there is nothing left to wait for.
    fn resolve_continuation_overlap(&mut self) -> usize {
        let existing = &self.raw_text.as_bytes()[..self.continuation_prefix_len];
        let incoming = self.continuation_pending.as_bytes();
        self.continuation_resolved = true;
        exact_continuation_overlap(existing, incoming)
    }
}

/// Empties a spool once the renderer has let go of its handles.
fn take_spool(spool: Spool) -> Vec<SemanticDelivery> {
    Rc::try_unwrap(spool).map(RefCell::into_inner).unwrap_or_default()
}

/// Whether a flush's output opens with the dim footnote block.
fn begins_footnote_projection(text: &str) -> bool {
    text.starts_with(FOOTNOTE_PROJECTION_PREFIX)
}

/// Tells a person the provider stopped before the answer was finished.
pub async fn emit_provider_length_notice(notices: &dyn NoticeSink, disposition: Disposition) {
    if disposition != Disposition::LengthLimited {
        return;
    }
    notices.push_system(LENGTH_LIMIT_NOTICE).await;
}

/// Reports only provider-confirmed premium serving, including missing evidence.
pub async fn emit_premium_serving_notice(
    notices: &dyn NoticeSink,
    preference: trogonai_harness_types::service_tier::ServiceTierPreference,
    served: Option<trogonai_harness_types::service_tier::ServedServiceTier>,
) {
    let message = match PremiumServingStatus::resolve(preference, served) {
        PremiumServingStatus::NotRequested => return,
        PremiumServingStatus::Confirmed => "Ultrafast serving confirmed by the provider.",
        PremiumServingStatus::Downgraded(_) => {
            "Ultrafast was requested, but the provider confirmed a different service tier. Billing follows the tier served."
        }
        PremiumServingStatus::Unconfirmed => {
            "Ultrafast was requested, but the provider did not confirm the service tier served."
        }
    };
    notices.push_system(message).await;
}

/// Settles a completion whose calls were dropped for hitting the length limit.
///
/// Answers with what the turn's history should record, which is the partial
/// answer and the blocker together, so a resumed turn can see both how far it
/// got and why it stopped.
pub async fn finish_length_limited_tool_call_completion(
    text: &dyn TextEmitter,
    completion: &ProviderCompletion,
    streamed_content_len: usize,
) -> String {
    let content = completion.content.as_deref().filter(|content| !content.is_empty());
    let normalized = content.map_or_else(String::new, normalize_assistant_text_for_display);
    let rendered = if normalized.is_empty() {
        LENGTH_LIMIT_BLOCKER.to_owned()
    } else {
        format!("{normalized}\n\n{LENGTH_LIMIT_BLOCKER}")
    };

    if content.is_some() && streamed_content_len != 0 {
        text.push_text(TextEmission::Operational("\n".to_owned())).await;
    } else if let Some(content) = content {
        text.push_text(TextEmission::AssistantSource(content.to_owned())).await;
        text.push_text(TextEmission::AssistantRendered(normalized)).await;
        text.push_text(TextEmission::Operational("\n\n".to_owned())).await;
    }
    text.push_text(TextEmission::Operational(LENGTH_LIMIT_BLOCKER.to_owned()))
        .await;
    text.push_text(TextEmission::Operational("\n".to_owned())).await;
    rendered
}

/// Flattens an answer into something a plain surface can print.
///
/// Emphasis markers and backticks come out, because a surface that cannot draw
/// them would otherwise print them, and blank space at either end goes too.
#[must_use]
pub fn normalize_assistant_text_for_display(raw_text: &str) -> String {
    let base = sanitize_assistant_text(raw_text);
    let mut out = String::with_capacity(base.len());
    let mut saw_visible_text = false;

    // Walk characters, not bytes: pushing each byte of a multi-byte character
    // as its own `char` re-encodes it as Latin-1, so a dash or an accent came
    // out as mojibake in every surface and in the history the model reads back.
    for ch in base.chars() {
        if !saw_visible_text && matches!(ch, ' ' | '\t' | '\r' | '\n') {
            continue;
        }
        saw_visible_text = true;
        if ch == '*' || ch == '`' {
            continue;
        }
        out.push(ch);
    }

    let trimmed = out.trim_end_matches([' ', '\t', '\r', '\n']);
    if trimmed.len() == out.len() {
        out
    } else {
        trimmed.to_owned()
    }
}

/// What a finished stream should be remembered as.
///
/// An answer with a fenced block keeps its raw source: the fence is what makes
/// the block a block, and an answer that read as code before being written down
/// should read as code when it is read back.
#[must_use]
pub fn history_text_for_completed_stream<'text>(raw_text: &'text str, normalized_text: &'text str) -> &'text str {
    for line in raw_text.split('\n') {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            return raw_text;
        }
    }
    normalized_text
}

#[async_trait::async_trait(?Send)]
impl PendingAnswer for StreamChunkContext<'_> {
    async fn flush(&mut self) {
        Self::flush(self).await;
    }

    fn rows(&mut self) -> &mut ProvisionalToolStatuses {
        &mut self.provisional_statuses
    }
}

/// The last thing a turn says, in each of the forms it is needed in.
///
/// They are one answer looked at four ways, and telling them apart at each site is exactly what
/// lets the wrong one be used there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalAnswer {
    rendered: String,
    history: String,
    spoke: bool,
}

impl FinalAnswer {
    /// What the turn is left saying, given whatever text had arrived.
    #[must_use]
    pub fn of(shown: &str) -> Self {
        let spoke = !shown.trim_matches(TRIMMED).is_empty();
        let raw = if spoke { shown } else { NOTHING_TO_SAY };
        let normalized = normalize_assistant_text_for_display(raw);
        let rendered = if normalized.is_empty() {
            NOTHING_TO_SAY.to_owned()
        } else {
            normalized
        };
        let history = history_text_for_completed_stream(raw, &rendered).to_owned();
        Self {
            rendered,
            history,
            spoke,
        }
    }

    /// What a plain surface prints.
    #[must_use]
    pub fn rendered(&self) -> &str {
        &self.rendered
    }

    /// What the history keeps.
    #[must_use]
    pub fn history(&self) -> &str {
        &self.history
    }

    /// Whether the model said anything of its own.
    ///
    /// A turn that said nothing has the stand-in announced to it as an
    /// operational line, because it is the runtime speaking and not the model.
    #[must_use]
    pub const fn spoke(&self) -> bool {
        self.spoke
    }
}

/// Whether a byte is blank space before the answer has begun.
const fn is_trimmed_assistant_prefix_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

/// Whether the blank space an answer opens with would make its first line code.
fn has_response_leading_indented_code_prefix(prefix: &str) -> bool {
    prefix.starts_with('\t') || prefix.starts_with("    ")
}

/// Watches one attempt's stream on behalf of the turn.
///
/// That choice is this value.
pub struct AssistantStreamObserver<'stream, 'surface> {
    /// What the chunks are being written into.
    stream: &'stream mut StreamChunkContext<'surface>,
    /// What the request asked of the Vision tool.
    vision: VisionMode,
    summary: &'stream mut TurnSummaryAccumulator,
    /// The ids the turn has used, so a row opens under the id its call will have.
    call_ids: &'stream TurnCallIds,
}

impl<'stream, 'surface> AssistantStreamObserver<'stream, 'surface> {
    /// Watches `stream`, drawing rows the way `vision` calls for.
    #[must_use]
    pub const fn watching(
        stream: &'stream mut StreamChunkContext<'surface>,
        vision: VisionMode,
        summary: &'stream mut TurnSummaryAccumulator,
        call_ids: &'stream TurnCallIds,
    ) -> Self {
        Self {
            stream,
            vision,
            summary,
            call_ids,
        }
    }
}

#[async_trait(?Send)]
impl StreamObserver for AssistantStreamObserver<'_, '_> {
    async fn observe(&mut self, event: StreamEvent) {
        let update = match &event {
            StreamEvent::Content(chunk) => self.summary.consume_content(chunk),
            StreamEvent::Reasoning(chunk) => self.summary.consume_reasoning(chunk),
            StreamEvent::ToolArguments { chunk, .. } => self.summary.consume_tool_input(chunk),
            StreamEvent::ToolCallStarted { .. } | StreamEvent::Finished(_) => TokenProgressUpdate::Unchanged,
        };
        self.stream
            .publish_token_progress(update, self.summary.token_progress())
            .await;
        match event {
            StreamEvent::Content(chunk) => self.stream.on_content_chunk(&chunk).await,
            StreamEvent::Reasoning(chunk) => self.stream.on_reasoning_chunk(&chunk).await,
            StreamEvent::ToolArguments { chunk, .. } => {
                self.stream.on_tool_input_chunk(&chunk).await;
            }
            StreamEvent::ToolCallStarted { id, name } => {
                // A call the provider ran keeps its id, so a row that may be one does too.
                let id = if stream_start_may_have_executed_at_provider(self.stream.surfaces.registry, name.as_str()) {
                    id
                } else {
                    self.call_ids.renamed(&id).unwrap_or(id)
                };
                if self.vision == VisionMode::Required {
                    self.stream
                        .on_required_vision_tool_start(id.as_str(), &name, None)
                        .await;
                } else {
                    self.stream.on_tool_start(id.as_str(), &name, None).await;
                }
            }
            // The gateway step settles on this one rather than passing it on.
            StreamEvent::Finished(_) => {}
        }
    }
}

#[cfg(test)]
mod tests;
