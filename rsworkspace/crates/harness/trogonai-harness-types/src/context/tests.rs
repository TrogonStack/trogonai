use super::*;

#[test]
fn project_instruction_guidance_matches_the_contract_fixture() {
    assert!(PROJECT_INSTRUCTION_GUIDANCE.contains("Direct user instructions"));
    assert!(PROJECT_INSTRUCTION_GUIDANCE.contains("narrowest applicable project scope"));
}

#[test]
fn trim_chars_are_the_four_ascii_whitespace_bytes() {
    assert_eq!(TRIM_CHARS, [' ', '\t', '\r', '\n']);
}

#[test]
fn omission_and_retention_limits_match_context_contract() {
    assert_eq!(OMISSION_SOURCE_PREFIX_BYTES, 256);
    assert_eq!(RETAINED_OMISSION_COUNT, 32);
}
