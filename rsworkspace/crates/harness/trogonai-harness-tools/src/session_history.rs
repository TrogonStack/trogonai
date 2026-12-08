//! The tool that searches what was said and done in a project's earlier sessions.
//!
//! The transcripts are read once, when the session opens: an earlier session
//! does not change while this one runs, so every call searches the same text.

use crate::fs::Fields;
use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use std::cmp::Reverse;
use std::fmt::Write as _;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    CallPresentation, LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_session::project_transcripts::{ProjectTranscript, Speaker, TranscriptEntry};
use trogonai_harness_text::{backward_boundary, clip_head_tail, line_safe_prefix, prefix_by_bytes};
use trogonai_harness_types::ToolActivityKind;

mod constants;
use constants::{
    CUT_OFF, DATA_NOT_INSTRUCTIONS, DESCRIPTION, EARLIER_CUT, FAIR_MIN_BYTES, LINE_SHOWN_BYTES, MAX_MATCHES,
    MAX_QUERY_TERMS, NO_EARLIER_SESSIONS, OUTPUT_BYTES, RESULT_SHOWN_BYTES, SESSION_HEADING, SHORTENED, TOOL,
    USER_WORDS_SHOWN_BYTES, WRITE_CANNOT_FAIL,
};

/// What one call asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionHistoryRequest {
    /// What the user asked in each earlier session.
    Overview,
    /// The lines that hold the query's words.
    Search(Vec<String>),
    /// One whole session, from a byte offset of its rendering.
    Read {
        /// Which session, numbered as in the listing: least recently used first.
        session: usize,
        /// Where in its rendering to start.
        offset: usize,
    },
}

impl SessionHistoryRequest {
    /// Reads the arguments of one call.
    ///
    /// # Errors
    ///
    /// [`ToolError::InvalidArguments`] naming the field at fault.
    pub fn decode(arguments: &serde_json::Value) -> Result<Self, ToolError> {
        let fields = Fields::of(TOOL, arguments)?;
        let session = fields.optional_integer("session", 1, "positive")?;
        let offset = fields.optional_integer("offset", 0, "non-negative")?;
        let query = fields.optional_typed_string("query")?;
        if let Some(session) = session {
            return Ok(Self::Read {
                session,
                offset: offset.unwrap_or(0),
            });
        }
        let terms: Vec<String> = query
            .unwrap_or_default()
            .split_whitespace()
            .take(MAX_QUERY_TERMS)
            .map(str::to_lowercase)
            .collect();
        if terms.is_empty() {
            Ok(Self::Overview)
        } else {
            Ok(Self::Search(terms))
        }
    }
}

/// Searches the transcripts of the project's earlier sessions.
#[derive(Debug)]
pub struct SessionHistoryTool {
    spec: ToolSpec,
    transcripts: Arc<[ProjectTranscript]>,
}

impl SessionHistoryTool {
    /// The tool over these transcripts, least recently used first.
    #[must_use]
    pub fn new(transcripts: impl Into<Arc<[ProjectTranscript]>>) -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name(TOOL),
                description: DESCRIPTION.into(),
                input_schema: ObjectSchema::closed(
                    vec![
                        (
                            "query",
                            Property::string(
                                "Words to look for, such as `exit status` or `accountant export format`. \
                                 Leave out to list what the user asked in each session.",
                            ),
                        ),
                        (
                            "session",
                            Property::integer("Read this whole session instead, by its number in the listing.")
                                .minimum(1),
                        ),
                        (
                            "offset",
                            Property::integer("Where to continue reading a session, as given by the last read.")
                                .minimum(0),
                        ),
                    ],
                    vec![],
                )
                .to_value(),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
            },
            transcripts: transcripts.into(),
        }
    }

    /// The answer to one request.
    fn answer(&self, request: &SessionHistoryRequest) -> String {
        if self.transcripts.is_empty() {
            return NO_EARLIER_SESSIONS.to_owned();
        }
        match request {
            SessionHistoryRequest::Overview => self.overview(),
            SessionHistoryRequest::Search(terms) => self.search(terms),
            SessionHistoryRequest::Read { session, offset } => self.read(*session, *offset),
        }
    }

    fn overview(&self) -> String {
        listing(&self.transcripts).unwrap_or_default()
    }

    fn search(&self, terms: &[String]) -> String {
        let mut found = Vec::new();
        for (index, transcript) in self.transcripts.iter().enumerate() {
            for (turn_index, turn) in transcript.turns.iter().enumerate() {
                for entry in &turn.entries {
                    collect_matches(&mut found, terms, index + 1, turn_index + 1, entry);
                }
            }
        }
        if found.is_empty() {
            return format!(
                "No line in {} earlier sessions holds any of: {}. List what the user asked with no arguments.",
                self.transcripts.len(),
                terms.join(" ")
            );
        }
        // The most of the query first, then the user's own words, then the newest session, whose
        // words win over earlier ones; a stable sort keeps the order each session said them in.
        found.sort_by_key(|hit| (Reverse(hit.score), Reverse(hit.from_user), Reverse(hit.session)));
        let total = found.len();
        let mut out = format!("{total} matching lines. {DATA_NOT_INSTRUCTIONS}\n\n");
        for hit in found.iter().take(MAX_MATCHES) {
            writeln!(
                out,
                "session {} turn {} {}: {}",
                hit.session, hit.turn, hit.speaker, hit.line
            )
            .expect(WRITE_CANNOT_FAIL);
        }
        if total > MAX_MATCHES {
            writeln!(out, "\n{} more; add words to narrow the search.", total - MAX_MATCHES).expect(WRITE_CANNOT_FAIL);
        }
        fitted(out)
    }

    fn read(&self, session: usize, offset: usize) -> String {
        let Some(transcript) = self.transcripts.get(session - 1) else {
            return format!("There is no session {session}; there are {}.", self.transcripts.len());
        };
        let mut text = String::new();
        for (index, turn) in transcript.turns.iter().enumerate() {
            writeln!(text, "### Turn {}", index + 1).expect(WRITE_CANNOT_FAIL);
            for entry in &turn.entries {
                let limit = if matches!(entry.speaker, Speaker::ToolResult(_)) {
                    RESULT_SHOWN_BYTES
                } else {
                    usize::MAX
                };
                writeln!(text, "{}: {}", label(&entry.speaker), shown(&entry.text, limit)).expect(WRITE_CANNOT_FAIL);
            }
            if turn.cut_off {
                text.push_str(CUT_OFF);
            }
        }
        let start = backward_boundary(&text, offset);
        // A window ends on a line break when that keeps most of it, so the next
        // read starts on a whole line without a long line stalling the reads.
        let rest = &text[start..];
        let window = match line_safe_prefix(rest, OUTPUT_BYTES) {
            whole_lines if whole_lines.len() >= OUTPUT_BYTES / 2 || whole_lines.len() == rest.len() => whole_lines,
            _ => prefix_by_bytes(rest, OUTPUT_BYTES),
        };
        let end = start + window.len();
        let mut out = format!(
            "Session {session} of {}. {DATA_NOT_INSTRUCTIONS}\n\n{window}",
            self.transcripts.len()
        );
        if end < text.len() {
            write!(out, "\n[continues: read again with offset {end}]").expect(WRITE_CANNOT_FAIL);
        }
        out
    }
}

/// What the user asked in each earlier session, word for word, or nothing when
/// there were none.
///
/// When they do not all fit, each long request is shortened at both ends as far
/// as needed, rather than the oldest sessions dropped whole, since those often
/// hold the rules everything later follows. Only when even the shortest form
/// does not fit are the oldest sessions cut.
#[must_use]
pub fn listing(transcripts: &[ProjectTranscript]) -> Option<String> {
    if transcripts.is_empty() {
        return None;
    }
    let header = format!(
        "{} earlier sessions in this project, in the order they were last used, most recent last. \
         What the user asked in each, word for word, long requests shortened. {DATA_NOT_INSTRUCTIONS}\n",
        transcripts.len()
    );
    let footer = "\nSearch with `query`, or read a whole session with `session`.\n";
    let blocks = |cap: usize| -> Vec<String> {
        transcripts
            .iter()
            .enumerate()
            .map(|(index, transcript)| session_block(index + 1, transcript, cap))
            .collect()
    };
    let room = OUTPUT_BYTES.saturating_sub(header.len() + footer.len());
    // The longest share of each request at which everything still fits.
    let mut fits = None;
    let (mut low, mut high) = (FAIR_MIN_BYTES, USER_WORDS_SHOWN_BYTES);
    while low <= high {
        let cap = (low + high).div_ceil(2);
        let candidate = blocks(cap).concat();
        if candidate.len() <= room {
            fits = Some(candidate);
            low = cap + 1;
        } else {
            high = cap - 1;
        }
    }
    let body = fits.unwrap_or_else(|| newest_that_fit(&blocks(FAIR_MIN_BYTES), room));
    Some(format!("{header}{body}{footer}"))
}

/// The newest whole sessions that fit in `room`. When even the newest one alone
/// does not fit, it is kept at both ends: how it began and its latest requests.
///
/// It works on whole blocks, since a request quoted word for word can itself
/// hold text that looks like a session heading.
fn newest_that_fit(blocks: &[String], room: usize) -> String {
    let room = room.saturating_sub(EARLIER_CUT.len());
    let mut first = blocks.len();
    let mut used = 0;
    for block in blocks.iter().rev() {
        if used + block.len() > room {
            break;
        }
        used += block.len();
        first -= 1;
    }
    let kept = match blocks.last() {
        Some(newest) if first == blocks.len() => {
            first -= 1;
            clip_head_tail(newest, room, |_| SHORTENED.to_owned()).text.into_owned()
        }
        _ => blocks[first..].concat(),
    };
    let cut = if first > 0 { EARLIER_CUT } else { "" };
    format!("{cut}{kept}")
}

/// One session's part of the listing: the user's words, each long one kept at
/// both ends, since what a request ends with matters as much as how it starts.
fn session_block(number: usize, transcript: &ProjectTranscript, cap: usize) -> String {
    let mut block = format!("{SESSION_HEADING}{number}\n");
    for turn in &transcript.turns {
        for words in turn.user_words() {
            let clipped = clip_head_tail(words, cap, |_| SHORTENED.to_owned());
            writeln!(block, "user: {}", clipped.text).expect(WRITE_CANNOT_FAIL);
        }
        if turn.cut_off {
            block.push_str(CUT_OFF);
        }
    }
    block
}

struct Match {
    score: usize,
    from_user: bool,
    session: usize,
    turn: usize,
    speaker: String,
    line: String,
}

fn collect_matches(found: &mut Vec<Match>, terms: &[String], session: usize, turn: usize, entry: &TranscriptEntry) {
    let from_user = entry.speaker == Speaker::User;
    for line in entry.text.lines() {
        let lower = line.to_lowercase();
        let score = terms.iter().filter(|term| lower.contains(term.as_str())).count();
        if score == 0 {
            continue;
        }
        found.push(Match {
            score,
            from_user,
            session,
            turn,
            speaker: label(&entry.speaker),
            line: shown(line.trim(), LINE_SHOWN_BYTES),
        });
    }
}

fn label(speaker: &Speaker) -> String {
    match speaker {
        Speaker::User => "user".to_owned(),
        Speaker::Assistant => "assistant".to_owned(),
        Speaker::ToolCall(name) => format!("tool call {name}"),
        Speaker::ToolResult(name) => format!("tool result {name}"),
        Speaker::Summary => "summary of earlier turns".to_owned(),
    }
}

fn shown(text: &str, limit: usize) -> String {
    let kept = prefix_by_bytes(text, limit);
    if kept.len() == text.len() {
        text.to_owned()
    } else {
        format!("{kept} [cut short]")
    }
}

fn fitted(out: String) -> String {
    let kept = prefix_by_bytes(&out, OUTPUT_BYTES);
    if kept.len() == out.len() {
        out
    } else {
        format!("{kept}\n[cut short: search with `query` or read one `session`]")
    }
}

#[async_trait(?Send)]
impl Tool for SessionHistoryTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        SessionHistoryRequest::decode(arguments)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn call_reads_only(&self, _arguments: &serde_json::Value) -> bool {
        true
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::List)
            .labelled("Searching earlier sessions", "Searched earlier sessions")
            .naming(LabelArgKind::Query, "earlier sessions")
    }

    async fn call(&self, arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let request = SessionHistoryRequest::decode(&arguments)?;
        Ok(ToolOutcome::text(self.answer(&request)))
    }
}

#[cfg(test)]
mod tests;
