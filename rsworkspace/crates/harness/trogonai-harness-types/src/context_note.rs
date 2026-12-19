//! Trusted runtime guidance travels separately from raw tool output.

use serde::{Deserialize, Serialize};

mod constants;
pub use constants::CONTEXT_NOTE_GUIDANCE;

/// The authority that produced a context update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextNoteKind {
    /// Project instructions admitted for a tool target.
    ScopedRules,
    /// Previously delivered rules apply again in this turn.
    ScopedRuleReminder,
    /// A previously admitted source is confirmed unavailable.
    ScopedRulesUnavailable,
    /// Transient runtime guidance admitted at the current execution boundary.
    RuntimeGuidance,
    /// A completed step's status, kept apart from tool output.
    StepStatus,
    /// A settled answer's status, replayed after that answer.
    AnswerStatus,
    /// A complete replacement for captured runtime context.
    RuntimeContext(CapturedRuntimeContext),
    /// A resumed shell registry no longer owns prior handles.
    StaleShellHandles,
    /// A named skill was used in this turn.
    SkillUsed {
        /// The instructions the turn's prompt carried, kept so a later request
        /// repeats that prompt byte for byte and the provider's cached prefix
        /// still matches. Absent on turns stored before they were kept.
        recovery_text: Option<String>,
    },
}

/// The source actually admitted, qualified by the admitted revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSourceStamp {
    /// Logical instruction source, preserving its authority boundary.
    pub source: String,
    /// Digest of the admitted source bytes.
    pub revision: crate::hash::ContentHash,
}

/// Guidance authored by the runtime rather than extracted from tool prose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextNote {
    /// Why this note was admitted.
    pub kind: ContextNoteKind,
    /// Source-qualified admitted revisions, empty for source-free runtime notes.
    pub sources: Vec<ContextSourceStamp>,
    /// Admitted guidance before carrier escaping.
    pub text: String,
}

/// Frozen instruction context captured from the admitted host surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapturedRuntimeContext {
    /// Fixed surface instructions at first admission.
    pub fixed: Vec<String>,
    /// Complete runtime context at first admission.
    pub current: Vec<String>,
}

impl CapturedRuntimeContext {
    /// Complete admitted context used when an update replaces the initial snapshot.
    #[must_use]
    pub fn render(&self) -> String {
        self.fixed
            .iter()
            .chain(&self.current)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// The execution boundary at which guidance became visible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedContextNote {
    /// Guidance and its authority.
    pub note: ContextNote,
    /// Completed tool rounds preceding the note.
    pub after_tool_steps: usize,
}

/// Escapes protocol tag prefixes, including mixed-case impostors.
#[must_use]
pub fn escape_context_tags(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for (index, ch) in text.char_indices() {
        let tail = &text[index..];
        if ch == '<'
            && [
                "<context-note",
                "</context-note",
                "<scoped-rules",
                "</scoped-rules",
                "<scoped-rule-reminder",
                "</scoped-rule-reminder",
                "<runtime-context",
                "</runtime-context",
            ]
            .iter()
            .any(|tag| {
                tail.get(..tag.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(tag))
            })
        {
            escaped.push_str("&lt;");
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

/// The instructions of the skills a turn named, as its prompt carried them.
///
/// A turn records one skill-used note, holding every skill it named.
#[must_use]
pub fn named_skill_text(notes: &[PersistedContextNote]) -> Option<&str> {
    notes.iter().find_map(|persisted| match &persisted.note.kind {
        ContextNoteKind::SkillUsed { recovery_text } => recovery_text.as_deref(),
        _ => None,
    })
}

/// The user message a turn sends: what was typed, then the instructions of
/// the skills it named. Every request of the session builds it the same way.
#[must_use]
pub fn prompt_with_skills(prompt: &str, skill_text: &str) -> String {
    if skill_text.is_empty() {
        prompt.to_owned()
    } else {
        format!("{prompt}\n\n{}", escape_context_tags(skill_text))
    }
}

impl ContextNote {
    /// Renders a trusted envelope while escaping all source-authored bodies.
    #[must_use]
    pub fn render(&self) -> String {
        let kind = match &self.kind {
            ContextNoteKind::ScopedRules => "scoped-rules",
            ContextNoteKind::ScopedRuleReminder => "scoped-rule-reminder",
            ContextNoteKind::ScopedRulesUnavailable => "scoped-rules-unavailable",
            ContextNoteKind::RuntimeGuidance => "runtime-guidance",
            ContextNoteKind::StepStatus | ContextNoteKind::AnswerStatus => "step-status",
            ContextNoteKind::RuntimeContext(_) => "runtime-context",
            ContextNoteKind::StaleShellHandles => "stale-shell-handles",
            ContextNoteKind::SkillUsed { .. } => "skill-used",
        };
        let mut text = format!("<context-note kind=\"{kind}\">\n");
        for stamp in &self.sources {
            let attribute = |value: &str| value.replace('&', "&amp;").replace('<', "&lt;").replace('\"', "&quot;");
            text.push_str(&format!(
                "<source path=\"{}\" revision=\"{}\"/>\n",
                attribute(&stamp.source),
                attribute(&stamp.revision.to_string())
            ));
        }
        let body = match &self.kind {
            ContextNoteKind::RuntimeContext(snapshot) => snapshot.render(),
            _ => self.text.clone(),
        };
        text.push_str(&escape_context_tags(&body));
        text.push_str("\n</context-note>");
        text
    }
}
