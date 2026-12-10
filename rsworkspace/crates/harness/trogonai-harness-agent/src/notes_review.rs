//! Checking the project notes against what the user said in earlier sessions.
//!
//! Notes are written by the agent, and an agent can write a wrong one: a later
//! session that trusts it repeats the mistake every session after. Before the
//! first turn of a new session, one model call is shown the notes and what the
//! user said and did in the sessions since they were last checked, and rewrites
//! them so the user's own words win.
//!
//! It runs at the start of the next session rather than at the end of the last
//! one because sessions crash and some never end cleanly. A review that fails
//! leaves the notes as they were; the turn goes on either way.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use trogonai_harness_contracts::provider::{AttemptOwner, ProviderOptions, RequestOptions, ToolChoice, VerifiedImages};
use trogonai_harness_contracts::{ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_gateway::capabilities::Capabilities;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_session::SessionStore;
use trogonai_harness_session::project_transcripts::{ProjectTranscript, Speaker, TranscriptTurn, earlier_transcripts};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_text::boundary::forward_boundary;
use trogonai_harness_types::{FinishReason, Message, ModelId, ReasoningEffort, SessionId, UnixMillis, hex};

use crate::constants::AGENT_TRACE_SCOPE;
use crate::gateway_step::{GatewayStep, Watching, stream_gateway_completion};
use crate::project_notes::{Kept, NOTES_LIMIT_BYTES, NOTES_PATH, ProjectNotes, cut_short};
use crate::prompt_queue::QueuedPrompt;
use crate::runtime_config::RuntimeConfig;

mod constants;
use constants::{
    ANSWER_LIMIT_BYTES, CALL_LIMIT_BYTES, INSTRUCTIONS, MAX_OUTPUT_TOKENS, REVIEWED_PATH, TRANSCRIPT_LIMIT_BYTES,
    USER_WORDS_LIMIT_BYTES,
};

/// How far each earlier session has been checked against the notes, by
/// session id.
///
/// Compaction replaces a session's early turns with a summary, so a count
/// alone would point past turns never shown, and a digest of the last turn
/// alone matches a later turn that repeats it. The checked turns are named by
/// their count and a digest of all of them: when those no longer match, the
/// whole session is checked again. A review shown something twice costs a
/// call; one that skips it keeps a wrong note.
///
/// Each line also keeps when the session was last written as of the check, so
/// a new session reads only the earlier sessions written since: reading every
/// one of them costs seconds in a project with many.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Reviewed(BTreeMap<String, Checked>);

/// The first `turns` turns of a session, a digest of them, and when the
/// session was last written as of the check.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Checked {
    turns: usize,
    digest: String,
    written: UnixMillis,
}

impl Reviewed {
    /// The record as written in the file; lines it cannot read are skipped.
    fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .filter_map(|line| match *line.split_whitespace().collect::<Vec<_>>() {
                    [id, turns, digest, written] => {
                        let checked = Checked {
                            turns: turns.parse().ok()?,
                            digest: digest.to_owned(),
                            written: UnixMillis::new(written.parse().ok()?),
                        };
                        Some((id.to_owned(), checked))
                    }
                    _ => None,
                })
                .collect(),
        )
    }

    /// The record kept beside `notes`; empty when it cannot be read.
    pub(crate) async fn read(notes: &ProjectNotes) -> Self {
        match notes.read_at(REVIEWED_PATH).await {
            Kept::Text(text) => Self::parse(&text),
            Kept::Missing | Kept::Refused => Self::default(),
        }
    }

    /// Whether the session `id`, last written at `updated_at`, was checked
    /// whole and has not been written since.
    pub(crate) fn unchanged(&self, id: &SessionId, updated_at: UnixMillis) -> bool {
        self.0
            .get(id.as_str())
            .is_some_and(|checked| checked.written == updated_at)
    }

    /// The record as the file holds it.
    fn render(&self) -> String {
        self.0.iter().fold(String::new(), |mut text, (id, checked)| {
            let _ = writeln!(
                text,
                "{id} {} {} {}",
                checked.turns,
                checked.digest,
                checked.written.as_millis()
            );
            text
        })
    }

    /// The turns of each earlier session not yet checked, oldest session first.
    fn pending<'a>(&self, earlier: &'a [ProjectTranscript]) -> Vec<Pending<'a>> {
        earlier
            .iter()
            .filter_map(|session| {
                let from = self
                    .0
                    .get(session.id.as_str())
                    .filter(|checked| {
                        session
                            .turns
                            .get(..checked.turns)
                            .is_some_and(|turns| turns_digest(turns) == checked.digest)
                    })
                    .map_or(0, |checked| checked.turns);
                (session.turns.len() > from).then_some(Pending { session, from })
            })
            .collect()
    }

    /// Records every turn of `earlier` as checked, with when each session was
    /// last written; returns whether the record changed.
    ///
    /// Run once the turns [`Self::pending`] named were checked: every other
    /// turn of them already was.
    fn record(&mut self, earlier: &[ProjectTranscript]) -> bool {
        let mut changed = false;
        for session in earlier {
            let checked = Checked {
                turns: session.turns.len(),
                digest: turns_digest(&session.turns),
                written: session.updated_at,
            };
            let previous = self.0.insert(session.id.as_str().to_owned(), checked.clone());
            changed |= previous.as_ref() != Some(&checked);
        }
        changed
    }
}

/// The project's earlier sessions a review of `notes` would be shown,
/// least recently used first: every one but `current`, leaving out those it
/// checked whole and nobody has written since. Reading a session costs as
/// much as it is long, and a project can hold hundreds.
pub async fn unchecked_sessions(
    notes: &ProjectNotes,
    store: &SessionStore,
    host: &SessionHost<'_>,
    current: Option<&SessionId>,
) -> Vec<ProjectTranscript> {
    let reviewed = Reviewed::read(notes).await;
    earlier_transcripts(store, host, current, |summary| {
        reviewed.unchanged(&summary.id, summary.updated_at_ms)
    })
    .await
}

/// What a run of turns said and did, reduced to a short stable name for it.
fn turns_digest(turns: &[TranscriptTurn]) -> String {
    let mut hasher = Sha256::new();
    for turn in turns {
        for entry in &turn.entries {
            hasher.update(format!("{:?}", entry.speaker).as_bytes());
            hasher.update([0]);
            hasher.update(entry.text.as_bytes());
            hasher.update([0]);
        }
        hasher.update([1]);
    }
    hex::encode(&hasher.finalize()[..8])
}

/// An earlier session with turns not yet checked against the notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pending<'a> {
    /// The session.
    session: &'a ProjectTranscript,
    /// The first of its turns not yet checked.
    from: usize,
}

impl Pending<'_> {
    fn turns(&self) -> &[TranscriptTurn] {
        self.session.turns.get(self.from..).unwrap_or_default()
    }
}

/// What the review is shown of the sessions, within [`TRANSCRIPT_LIMIT_BYTES`].
///
/// Everything fits in most projects. When it does not, the agent's own words
/// and the arguments of its calls go first, then the oldest sessions: a later
/// instruction outranks an earlier one, and the user's words outrank the rest.
fn shown_sessions(pending: &[Pending<'_>]) -> String {
    let full: Vec<String> = pending.iter().map(|session| session_text(session, true)).collect();
    if full.iter().map(String::len).sum::<usize>() <= TRANSCRIPT_LIMIT_BYTES {
        return full.concat();
    }
    let mut kept = Vec::new();
    let mut room = TRANSCRIPT_LIMIT_BYTES;
    for session in pending.iter().rev() {
        let text = session_text(session, false);
        if text.len() > room {
            if kept.is_empty() {
                kept.push(tail_by_bytes(&text, room).to_owned());
            }
            break;
        }
        room -= text.len();
        kept.push(text);
    }
    let left_out = pending.len() - kept.len();
    kept.reverse();
    let shown = kept.concat();
    if left_out == 0 {
        shown
    } else {
        format!("[{left_out} older sessions left out]\n\n{shown}")
    }
}

/// One session as the review is shown it: everything it is shown when `full`,
/// otherwise the user's words and the names of the calls made.
fn session_text(pending: &Pending<'_>, full: bool) -> String {
    let mut text = format!("## Session {}\n", pending.session.id.as_str());
    for turn in pending.turns() {
        for entry in &turn.entries {
            let words = entry.text.trim();
            let line = match &entry.speaker {
                Speaker::User => format!("User: {}", cut_short(words, USER_WORDS_LIMIT_BYTES, "words")),
                Speaker::Summary => format!(
                    "Summary of earlier turns: {}",
                    cut_short(words, ANSWER_LIMIT_BYTES, "summary")
                ),
                Speaker::ToolCall(tool) if full => {
                    format!("Called {tool}: {}", cut_short(words, CALL_LIMIT_BYTES, "call"))
                }
                Speaker::ToolCall(tool) => format!("Called {tool}"),
                Speaker::Assistant if full => format!("Agent: {}", cut_short(words, ANSWER_LIMIT_BYTES, "answer")),
                Speaker::Assistant | Speaker::ToolResult(_) => continue,
            };
            text.push_str(&line);
            text.push('\n');
        }
        if turn.cut_off {
            text.push_str("(the session ended during this turn)\n");
        }
    }
    text.push('\n');
    text
}

fn tail_by_bytes(text: &str, limit: usize) -> &str {
    &text[forward_boundary(text, text.len().saturating_sub(limit))..]
}

/// The request asking `model` to rewrite `notes` against `sessions`.
fn review_request(model: ModelId, provider: ProviderOptions, notes: &str, sessions: &str) -> ProviderRequest {
    let notes = if notes.trim().is_empty() {
        "(none yet)"
    } else {
        notes.trim()
    };
    ProviderRequest {
        model,
        messages: vec![
            Message::system(INSTRUCTIONS),
            Message::user(format!(
                "The notes now ({NOTES_PATH}):\n{notes}\n\nThe sessions since they were last checked, oldest first:\n\n{sessions}"
            )),
        ],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::None,
        options: RequestOptions {
            max_output_tokens: Some(MAX_OUTPUT_TOKENS),
            retries: AttemptOwner::Transport,
            provider,
            ..RequestOptions::default()
        },
        images: VerifiedImages::none(),
    }
}

/// The notes a review answered with, or nothing when the answer cannot be
/// notes: empty, or too long for a turn to be shown once its closing newline
/// is added. Notes one byte over would stop every later review from reading them.
fn notes_from_answer(answer: &str) -> Option<String> {
    let mut text = answer.trim();
    if let Some(fenced) = text.strip_prefix("```")
        && let Some(fenced) = fenced.strip_suffix("```")
    {
        text = fenced.split_once('\n').map_or("", |(_, body)| body).trim();
    }
    (!text.is_empty() && text.len() < NOTES_LIMIT_BYTES).then(|| format!("{text}\n"))
}

/// How a review came out.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// Every earlier session was already checked.
    NothingNew,
    /// The notes already agreed with the sessions.
    Unchanged,
    /// The notes were rewritten.
    Rewritten,
    /// The review did not finish; the notes were left as they were.
    Failed(&'static str),
}

/// What a review asks its model through.
pub struct ReviewCall<'a> {
    /// What serves the request.
    pub provider: &'a dyn StreamProvider,
    /// The attempt, accounted the way any other call is.
    pub step: GatewayStep<'a>,
    /// Where the review is written down.
    pub tracer: &'a Tracer,
    /// What that record is filed under.
    pub context: TraceContext,
}

/// The notes and the earlier sessions to check them against, when this turn
/// opens a new session and the `notes_review` setting asks for a review.
#[must_use]
pub fn due<'a>(config: &'a RuntimeConfig, job: &QueuedPrompt) -> Option<(&'a ProjectNotes, &'a [ProjectTranscript])> {
    let (Some(notes), Some(earlier)) = (&config.project_notes, &config.notes_review) else {
        return None;
    };
    (job.history.is_empty() && job.recovery.is_none()).then_some((notes, &**earlier))
}

/// Checks `notes` against the `earlier` sessions not yet checked, before the
/// first turn of a new session reads them; see [`due`].
///
/// Sessions the review had to leave out to stay within its limit are recorded
/// as checked with the rest: later sessions outrank them, and showing them to
/// every later review would crowd out the newer ones.
pub async fn review_before_first_turn(
    call: ReviewCall<'_>,
    notes: &ProjectNotes,
    earlier: &[ProjectTranscript],
    config: &RuntimeConfig,
    job: &QueuedPrompt,
) {
    let (tracer, context) = (call.tracer, call.context);
    match review(call, notes, earlier, config, job).await {
        Outcome::Failed(reason) => {
            trace_event!(
                tracer,
                AGENT_TRACE_SCOPE,
                "notes_review_failed",
                context,
                "reason={reason}"
            );
        }
        Outcome::Rewritten => trace_event!(tracer, AGENT_TRACE_SCOPE, "notes_review_rewritten", context),
        Outcome::Unchanged => trace_event!(tracer, AGENT_TRACE_SCOPE, "notes_review_unchanged", context),
        Outcome::NothingNew => {}
    }
}

async fn review(
    call: ReviewCall<'_>,
    notes: &ProjectNotes,
    earlier: &[ProjectTranscript],
    config: &RuntimeConfig,
    job: &QueuedPrompt,
) -> Outcome {
    let current = match notes.read().await {
        Kept::Refused => return Outcome::Failed("notes_unreadable"),
        Kept::Missing => String::new(),
        Kept::Text(text) if text.len() > NOTES_LIMIT_BYTES => return Outcome::Failed("notes_too_long"),
        Kept::Text(text) => text,
    };
    let mut reviewed = match notes.read_at(REVIEWED_PATH).await {
        Kept::Refused => return Outcome::Failed("record_unreadable"),
        Kept::Missing => Reviewed::default(),
        Kept::Text(text) => Reviewed::parse(&text),
    };
    let pending = reviewed.pending(earlier);
    if pending.is_empty() {
        if reviewed.record(earlier) {
            save_record(call.tracer, call.context, notes, &reviewed).await;
        }
        return Outcome::NothingNew;
    }
    let sessions = shown_sessions(&pending);
    trace_event!(
        call.tracer,
        AGENT_TRACE_SCOPE,
        "notes_review_start",
        call.context,
        "sessions={} shown_bytes={}",
        pending.len(),
        sessions.len()
    );
    let model = job.route.model.clone();
    let provider = ProviderOptions {
        service_tier: config.settings.service_tier,
        routing: config.settings.routing.for_provider(job.provider),
        ..Capabilities::for_model(model.as_str()).provider_options(&ReasoningEffort::Auto, false)
    };
    let request = review_request(model, provider, &current, &sessions);
    let mut streamed = String::new();
    let settled = match stream_gateway_completion(
        call.provider,
        request,
        call.step,
        &mut Watching(|event| {
            if let StreamEvent::Content(chunk) = event {
                streamed.push_str(&chunk);
            }
        }),
    )
    .await
    {
        Ok(settled) => settled,
        Err(_) => return Outcome::Failed("model_unavailable"),
    };
    if settled.completion.finish_reason != Some(FinishReason::Stop) || !settled.completion.tool_calls.is_empty() {
        return Outcome::Failed("answer_incomplete");
    }
    if streamed.is_empty() {
        streamed = settled.completion.content.unwrap_or_default();
    }
    let Some(rewritten) = notes_from_answer(&streamed) else {
        return Outcome::Failed("answer_not_notes");
    };
    let changed = rewritten.trim() != current.trim();
    if changed && !notes.write(&rewritten).await {
        return Outcome::Failed("notes_unwritable");
    }
    reviewed.record(earlier);
    save_record(call.tracer, call.context, notes, &reviewed).await;
    if changed {
        Outcome::Rewritten
    } else {
        Outcome::Unchanged
    }
}

async fn save_record(tracer: &Tracer, context: TraceContext, notes: &ProjectNotes, reviewed: &Reviewed) {
    if !notes.write_at(REVIEWED_PATH, &reviewed.render()).await {
        trace_event!(tracer, AGENT_TRACE_SCOPE, "notes_review_record_unwritable", context);
    }
}

#[cfg(test)]
mod tests;
