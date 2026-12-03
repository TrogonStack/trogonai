use trogonai_harness_types::context_note::ContextSourceStamp;
use trogonai_harness_types::hash::ContentHash;

use super::*;

fn included(id: &str, label: &str, revision: u8) -> wit::IncludedInstruction {
    wit::IncludedInstruction {
        source: wit::InstructionSource {
            id: id.to_owned(),
            label: label.to_owned(),
        },
        scope: wit::InstructionScope::Workspace,
        content_revision: wit::Revision {
            value: vec![revision; 32],
        },
        span: wit::TextSpan {
            start_byte: 0,
            end_byte: 10,
        },
        included_bytes: 4,
    }
}

fn batch(included: Vec<wit::IncludedInstruction>) -> wit::InstructionBatch {
    wit::InstructionBatch {
        based_on: wit::Revision { value: Vec::new() },
        model_context: Some("rules".to_owned()),
        included,
        evaluated_targets: Vec::new(),
        unavailable_sources: Vec::new(),
        omissions: Vec::new(),
        omission_overflow: Vec::new(),
        truncations: Vec::new(),
        notices: Vec::new(),
    }
}

#[test]
fn a_later_step_reports_only_files_the_turn_has_not_seen_at_that_revision() {
    let seen = [ContextSourceStamp {
        source: "a".to_owned(),
        revision: ContentHash::from_bytes([1; 32]),
    }];
    let batch = batch(vec![
        included("a", "AGENTS.md", 1),
        included("b", "crates/AGENTS.md", 2),
    ]);

    let reports = rule_reports(&batch, &seen);

    assert_eq!(
        reports.iter().map(|report| report.path.as_str()).collect::<Vec<_>>(),
        ["crates/AGENTS.md"]
    );
}

#[test]
fn a_file_seen_at_another_revision_is_reported_again() {
    let seen = [ContextSourceStamp {
        source: "a".to_owned(),
        revision: ContentHash::from_bytes([1; 32]),
    }];

    let reports = rule_reports(&batch(vec![included("a", "AGENTS.md", 9)]), &seen);

    assert_eq!(reports.len(), 1);
}
