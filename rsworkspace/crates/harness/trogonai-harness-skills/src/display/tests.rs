use std::fmt::Write as _;

use trogonai_harness_text::ModelScalar;

use super::*;
use crate::contract::MAX_NAME_BYTES;

const PREVIEW_BYTES: usize = 4 * 1024;

fn build_output(name: &str, with_notice: bool, tail: &str) -> String {
    let mut out = String::new();
    if with_notice {
        out.push_str(DISCOVERY_MODEL_NOTICE);
    }
    out.push_str(CONTENT_NAME_PREFIX);
    write!(out, "{}", ModelScalar::encode(name)).expect("writing into a String cannot fail");
    out.push_str(tail);
    out
}

#[test]
fn skill_display_names_round_trip_the_generated_result_header_within_its_preview() {
    let names = [
        "workflow",
        "quotes\" & <name> ' café",
        "literal &quot; &amp;",
        "line\u{85}\u{2028}\u{2029}break",
        &"\"".repeat(MAX_NAME_BYTES),
    ];
    for name in names {
        for with_notice in [false, true] {
            let output = build_output(name, with_notice, "\" location=\"/skills/");
            let output = format!("{}{}", output, "long-path".repeat(600));
            let preview = &output[..output.len().min(PREVIEW_BYTES)];
            let mut buffer = [0u8; MAX_NAME_BYTES];
            assert_eq!(display_name_from_output(preview, &mut buffer), Some(name));
        }
    }
}

#[test]
fn skill_display_names_reject_unrelated_malformed_and_invalid_metadata() {
    let invalid = [
        "A quoted result: <skill_content name=\"workflow\" location=\"/skills/workflow\">",
        "<skill_content>body <skill_content name=\"workflow\" location=\"/skills/workflow\">",
        "<skill_content name=\"unfinished",
        "<skill_content name=\"workflow\">",
        "<skill_content name=\"\" location=\"/skills/workflow\">",
        "<skill_content name=\"bad&unknown;\" location=\"/skills/workflow\">",
        "<skill_content name=\"bad<value\" location=\"/skills/workflow\">",
        "<skill_content name=\"bad&#x0a;value\" location=\"/skills/workflow\">",
        "<skill_content name=\"../escape\" location=\"/skills/workflow\">",
        &format!(
            "<skill_content name=\"{}\" location=\"/skills/workflow\">",
            "a".repeat(MAX_NAME_BYTES + 1)
        ),
    ];
    for output in invalid {
        let mut buffer = [0u8; MAX_NAME_BYTES];
        assert_eq!(display_name_from_output(output, &mut buffer), None, "{output}");
    }
}

#[test]
fn skill_display_name_parsing_stays_bounded() {
    let corpus = [
        format!("{CONTENT_NAME_PREFIX}workflow\" location=\"/skills/workflow\">"),
        format!("{DISCOVERY_MODEL_NOTICE}{CONTENT_NAME_PREFIX}name&amp;value\" resource=\"SKILL.md\">"),
        format!("{CONTENT_NAME_PREFIX}bad&unknown;\" location=\"/skills/workflow\">"),
    ];
    for input in corpus {
        let mut buffer = [0u8; MAX_NAME_BYTES];
        let Some(name) = display_name_from_output(&input, &mut buffer) else {
            continue;
        };
        assert!(name.len() <= MAX_NAME_BYTES);
        assert!(invalid_skill_name_cause(name.as_bytes()).is_none());
    }
}
