//! The `/trace` transcript timeline. The rest of the report lives in
//! [`trogonai_harness_composition::trace_report`]; the timeline stays here
//! because it reads the terminal's retained transcript entries.

use trogonai_harness_composition::trace_report::write_trace_timestamp_ms;
use trogonai_harness_interaction::app_commands::{render_thematic_rule_timeline_body, render_timeline_entry_body};
use trogonai_harness_render::transcript_blocks::{Styles, TranscriptEntry, render_semantic_notice};

/// Formats retained transcript entries as a sanitized chronological timeline.
#[must_use]
pub fn write_transcript_timeline(entries: &[TranscriptEntry]) -> String {
    let mut out = String::new();
    let mut emitted = false;
    for entry in entries {
        let (kind, text) = transcript_entry_text(entry);
        if text.is_empty() {
            continue;
        }
        let body = if matches!(entry, TranscriptEntry::AssistantThematicRule { .. }) {
            render_thematic_rule_timeline_body(&text)
        } else {
            render_timeline_entry_body(&text)
        };
        if body.is_empty() {
            continue;
        }
        if emitted {
            out.push('\n');
        }
        write_trace_timestamp_ms(&mut out, entry.created_at_ms());
        out.push(' ');
        out.push_str(kind);
        out.push('\n');
        out.push_str(&body);
        emitted = true;
    }
    if !emitted {
        out.push_str("(empty after filtering)\n");
    }
    out
}

fn transcript_entry_text(entry: &TranscriptEntry) -> (&'static str, String) {
    match entry {
        TranscriptEntry::RawBytes { bytes, .. } => ("raw", String::from_utf8_lossy(bytes).into_owned()),
        TranscriptEntry::SemanticNotice { topic, tone, body, .. } => (
            "semantic notice",
            String::from_utf8_lossy(&render_semantic_notice(topic, *tone, body, Styles::default(), u16::MAX))
                .into_owned(),
        ),
        TranscriptEntry::UserTurn { turn, .. } => ("user", turn.text.clone()),
        TranscriptEntry::AssistantTurn { segments, .. } => {
            ("assistant", String::from_utf8_lossy(&segments.text).into_owned())
        }
        TranscriptEntry::AssistantTable { table, .. } => {
            let mut out = String::new();
            trogonai_harness_text::markdown_block_render::render_table_payload(table, &mut out);
            ("assistant table", out)
        }
        TranscriptEntry::AssistantCodeBlock { block, .. } => {
            let mut out = String::new();
            trogonai_harness_text::markdown_block_render::render_code_block_payload(block, &mut out);
            ("assistant code block", out)
        }
        TranscriptEntry::AssistantThematicRule { .. } => {
            let mut out = String::new();
            trogonai_harness_text::markdown_ansi::write_horizontal_rule(&mut out);
            ("assistant thematic rule", out)
        }
    }
}

#[cfg(test)]
#[path = "transcript_timeline_tests.rs"]
mod tests;
