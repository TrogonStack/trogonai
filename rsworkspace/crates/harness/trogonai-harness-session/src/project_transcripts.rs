//! The earlier sessions of a project, as what was said and what was done.
//!
//! A turn that a crash cut short is kept as far as its last recovery
//! checkpoint got, so what the user asked in it is never lost to the kill.

use crate::durable_state::{DurableSessionState, RecoveryCheckpoint};
use crate::listing::list_for_workspace;
use crate::store::SessionStore;
use crate::store_types::{ResumeOptions, SessionSummary};
use crate::writable::SessionHost;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{ExecutionMemory, SessionId, UnixMillis, UserTurn};

/// One earlier session, oldest turn first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTranscript {
    /// Which session this was.
    pub id: SessionId,
    /// When it was started.
    pub created_at: UnixMillis,
    /// When it was last written to; a session resumed later sorts by this.
    pub updated_at: UnixMillis,
    /// Its turns, oldest first.
    pub turns: Vec<TranscriptTurn>,
}

/// One turn of an earlier session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTurn {
    /// What was said and done, in order.
    pub entries: Vec<TranscriptEntry>,
    /// Whether the session ended before the turn did.
    pub cut_off: bool,
}

/// One thing said or done in a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptEntry {
    /// Who said it, or what produced it.
    pub speaker: Speaker,
    /// The words, as they were.
    pub text: String,
}

/// Who an entry came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Speaker {
    /// The person, including guidance they gave mid-turn.
    User,
    /// The model's own words.
    Assistant,
    /// A call the model made, with its arguments.
    ToolCall(String),
    /// What a call answered.
    ToolResult(String),
    /// Turns the session replaced with a summary.
    Summary,
}

impl TranscriptTurn {
    /// The person's words in this turn, in order.
    pub fn user_words(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .filter(|entry| entry.speaker == Speaker::User)
            .map(|entry| entry.text.as_str())
    }
}

/// The transcript of one stored session.
fn transcript_of(state: &DurableSessionState) -> ProjectTranscript {
    let mut turns: Vec<TranscriptTurn> = state.history.turns().iter().map(history_turn).collect();
    if let Some(checkpoint) = &state.recovery_checkpoint {
        turns.push(cut_off_turn(checkpoint));
    }
    ProjectTranscript {
        id: state.id.clone(),
        created_at: state.created_at,
        updated_at: state.updated_at,
        turns,
    }
}

/// Every other session filed under this store's project, least recently used
/// first, so a rule restated in a resumed session comes after the ones it replaces.
///
/// `current` is left out so a session never reads itself back, and so is
/// every session `skip` names: reading one costs as much as the session is
/// long. A session that cannot be read is skipped rather than failing the rest.
pub async fn earlier_transcripts(
    store: &SessionStore,
    host: &SessionHost<'_>,
    current: Option<&SessionId>,
    skip: impl Fn(&SessionSummary) -> bool,
) -> Vec<ProjectTranscript> {
    let options = ResumeOptions::default();
    let mut transcripts = Vec::new();
    for summary in list_for_workspace(store, host).await {
        if current == Some(&summary.id) {
            continue;
        }
        if skip(&summary) {
            continue;
        }
        if let Ok(state) = store.load_read_only(&summary.id, &options, host).await {
            let transcript = transcript_of(&state);
            if !transcript.turns.is_empty() {
                transcripts.push(transcript);
            }
        }
    }
    transcripts.sort_by_key(|transcript| (transcript.updated_at, transcript.created_at));
    transcripts
}

fn history_turn(turn: &HistoryTurn) -> TranscriptTurn {
    match turn {
        HistoryTurn::CompactedSummary(summary) => {
            let mut entries = Vec::new();
            push(&mut entries, Speaker::Summary, &summary.summary);
            TranscriptTurn {
                entries,
                cut_off: false,
            }
        }
        HistoryTurn::Assistant(turn) => TranscriptTurn {
            entries: turn_entries(&turn.user, &turn.execution, Some(&turn.assistant)),
            cut_off: false,
        },
        HistoryTurn::Interrupted(turn) => TranscriptTurn {
            entries: turn_entries(&turn.user, &turn.execution, turn.assistant.as_deref()),
            cut_off: true,
        },
    }
}

fn cut_off_turn(checkpoint: &RecoveryCheckpoint) -> TranscriptTurn {
    TranscriptTurn {
        entries: turn_entries(
            &checkpoint.user,
            &checkpoint.execution,
            checkpoint.assistant_source.as_str(),
        ),
        cut_off: true,
    }
}

fn turn_entries(user: &UserTurn, execution: &ExecutionMemory, answer: Option<&str>) -> Vec<TranscriptEntry> {
    let mut entries = Vec::new();
    push(&mut entries, Speaker::User, &user.text);
    // Guidance can follow any round, including the last, so there is one more slot than rounds.
    for index in 0..=execution.tool_steps.len() {
        for steering in execution
            .steering
            .iter()
            .filter(|steering| steering.after_tool_steps == index)
        {
            push(&mut entries, Speaker::User, &steering.text);
        }
        let Some(step) = execution.tool_steps.get(index) else {
            continue;
        };
        if let Some(text) = &step.assistant {
            push(&mut entries, Speaker::Assistant, text);
        }
        for call in &step.tool_calls {
            push(
                &mut entries,
                Speaker::ToolCall(call.name.as_str().to_owned()),
                &call.arguments_json,
            );
        }
        for result in &step.tool_results {
            push(
                &mut entries,
                Speaker::ToolResult(result.tool_name.as_str().to_owned()),
                &result.output,
            );
        }
    }
    if let Some(answer) = answer {
        push(&mut entries, Speaker::Assistant, answer);
    }
    entries
}

fn push(entries: &mut Vec<TranscriptEntry>, speaker: Speaker, text: &str) {
    if !text.trim().is_empty() {
        entries.push(TranscriptEntry {
            speaker,
            text: text.to_owned(),
        });
    }
}

#[cfg(test)]
#[path = "project_transcripts_tests.rs"]
mod tests;
