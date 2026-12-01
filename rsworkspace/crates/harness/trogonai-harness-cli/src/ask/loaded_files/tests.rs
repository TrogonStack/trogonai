//! Unit tests for the `ask::loaded_files` module.

use std::path::PathBuf;

use serde_json::json;
use trogonai_harness_types::ContentHash;

use super::*;

fn stamp(source: &str, body: &[u8]) -> ContextSourceStamp {
    ContextSourceStamp {
        source: source.to_owned(),
        revision: ContentHash::of(body),
    }
}

fn turn_noting(kind: ContextNoteKind, sources: Vec<ContextSourceStamp>) -> HistoryTurn {
    let mut turn =
        trogonai_harness_types::AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("work in src"), "done");
    turn.execution
        .context_notes
        .push(trogonai_harness_types::context_note::PersistedContextNote {
            note: trogonai_harness_types::context_note::ContextNote {
                kind,
                sources,
                text: String::from("rules"),
            },
            after_tool_steps: 1,
        });
    turn.into()
}

#[test]
fn only_the_scoped_rules_this_run_delivered_follow_the_opening_ones() {
    let history = [
        turn_noting(ContextNoteKind::ScopedRules, vec![stamp("old/AGENTS.md", b"old")]),
        turn_noting(
            ContextNoteKind::ScopedRules,
            vec![stamp("AGENTS.md", b"root"), stamp("src/AGENTS.md", b"src")],
        ),
        turn_noting(
            ContextNoteKind::ScopedRuleReminder,
            vec![stamp("lib/AGENTS.md", b"lib")],
        ),
    ];

    assert_eq!(
        delivered_instructions(&[stamp("AGENTS.md", b"root")], &history, 1),
        vec![stamp("AGENTS.md", b"root"), stamp("src/AGENTS.md", b"src")]
    );
}

#[test]
fn instructions_come_before_skills_and_each_names_its_digest() {
    let files = loaded_files(
        &[ContextSourceStamp {
            source: String::from("AGENTS.md"),
            revision: ContentHash::of(b"rules"),
        }],
        &[LoadedSkillFile {
            skill: String::from("deploy"),
            path: PathBuf::from("/skills/deploy/SKILL.md"),
            content_hash: ContentHash::of(b"body"),
        }],
        |_| None,
    );

    assert_eq!(
        loaded_files_json(&files),
        json!([
            {"kind": "instruction", "path": "AGENTS.md", "delivered_sha256": ContentHash::of(b"rules").to_string()},
            {"kind": "skill", "skill": "deploy", "path": "/skills/deploy/SKILL.md", "sha256": ContentHash::of(b"body").to_string()},
        ])
    );
}

#[test]
fn loaded_files_json_serializes_to_the_bytes_the_json_macro_produced() {
    let files = loaded_files(
        &[ContextSourceStamp {
            source: String::from("AGENTS.md"),
            revision: ContentHash::of(b"rules"),
        }],
        &[LoadedSkillFile {
            skill: String::from("deploy"),
            path: PathBuf::from("/skills/deploy/SKILL.md"),
            content_hash: ContentHash::of(b"body"),
        }],
        |_| None,
    );
    let rules = ContentHash::of(b"rules");
    let body = ContentHash::of(b"body");

    assert_eq!(
        serde_json::to_string(&loaded_files_json(&files)).unwrap(),
        format!(
            r#"[{{"kind":"instruction","path":"AGENTS.md","delivered_sha256":"{rules}"}},{{"kind":"skill","path":"/skills/deploy/SKILL.md","sha256":"{body}","skill":"deploy"}}]"#
        )
    );
}

#[test]
fn an_instruction_names_its_whole_file_digest_beside_the_delivered_one() {
    let files = loaded_files(
        &[stamp("/workspace/AGENTS.md", b"section")],
        &[LoadedSkillFile {
            skill: String::from("deploy"),
            path: PathBuf::from("/skills/deploy/SKILL.md"),
            content_hash: ContentHash::of(b"body"),
        }],
        |source| (source == "/workspace/AGENTS.md").then(|| ContentHash::of(b"whole file")),
    );

    assert_eq!(
        loaded_files_json(&files),
        json!([
            {
                "kind": "instruction",
                "path": "/workspace/AGENTS.md",
                "delivered_sha256": ContentHash::of(b"section").to_string(),
                "sha256_at_end": ContentHash::of(b"whole file").to_string(),
            },
            {"kind": "skill", "skill": "deploy", "path": "/skills/deploy/SKILL.md", "sha256": ContentHash::of(b"body").to_string()},
        ])
    );
}

#[test]
fn a_relative_or_missing_instruction_source_has_no_file_digest() {
    assert_eq!(instruction_file_digest("AGENTS.md"), None);
    let missing = std::env::temp_dir().join("trogonai-no-such-dir/AGENTS.md");
    assert_eq!(instruction_file_digest(&missing.to_string_lossy()), None);
}
