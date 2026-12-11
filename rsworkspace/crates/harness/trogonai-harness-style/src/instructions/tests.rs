use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

fn load(files: &MemoryFileSystem) -> Option<Instructions> {
    block_on(load_instructions(files, Path::new("/w"), &FREEHAND_INSTRUCTION_FILES)).expect("memory files read")
}

#[test]
fn agents_md_wins_when_both_files_exist() {
    let files = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "agents guidance\n")
        .with_file("/w/CLAUDE.md", "claude guidance\n");

    assert_eq!(load(&files), Some(Instructions::new("AGENTS.md", "agents guidance\n")));
}

#[test]
fn claude_md_is_read_when_agents_md_is_missing() {
    let files = MemoryFileSystem::new().with_file("/w/CLAUDE.md", "claude guidance\n");

    assert_eq!(load(&files), Some(Instructions::new("CLAUDE.md", "claude guidance\n")));
}

#[test]
fn no_guidance_file_finds_nothing() {
    let files = MemoryFileSystem::new().with_file("/elsewhere/AGENTS.md", "not this workspace\n");

    assert_eq!(load(&files), None);
}

#[test]
fn an_empty_name_list_finds_nothing() {
    let files = MemoryFileSystem::new().with_file("/w/AGENTS.md", "agents guidance\n");

    let found = block_on(load_instructions(&files, Path::new("/w"), &[])).expect("memory files read");

    assert_eq!(found, None);
}

#[test]
fn guidance_goes_in_front_of_the_prompt_inside_a_named_block() {
    let instructions = Instructions::new("AGENTS.md", "Run the tests.\n");

    assert_eq!(
        instructions.prepend_to("Fix the bug."),
        "<instructions source=\"AGENTS.md\">\nRun the tests.\n</instructions>\n\nFix the bug."
    );
}

#[test]
fn guidance_without_a_final_newline_still_closes_on_its_own_line() {
    let instructions = Instructions::new("CLAUDE.md", "Be brief.");

    assert_eq!(
        instructions.prepend_to("Hi."),
        "<instructions source=\"CLAUDE.md\">\nBe brief.\n</instructions>\n\nHi."
    );
}

#[test]
fn guidance_joins_the_end_of_a_system_prompt_under_its_heading() {
    let found = Instructions::new("AGENTS.md", "Run the tests.\n");

    assert_eq!(
        found.append_to_system_prompt("You are an agent.\n"),
        "You are an agent.\n\n# Project context\n\nFrom AGENTS.md:\n\nRun the tests."
    );
}

#[test]
fn guidance_alone_makes_a_system_prompt_that_opens_with_its_heading() {
    let found = Instructions::new("CLAUDE.md", "Be brief.");

    assert_eq!(
        found.append_to_system_prompt(""),
        "# Project context\n\nFrom CLAUDE.md:\n\nBe brief."
    );
}

#[test]
fn a_joined_policy_keeps_its_guidance_and_review_and_names_the_file_in_its_digest() {
    let policy = PromptPolicy::new("You are an agent.")
        .with_turn_guidance("Keep going.")
        .with_finish_review("Check it.");
    let agents = Instructions::new("AGENTS.md", "Run the tests.");

    let joined = agents.join_system_prompt(&policy);

    assert_eq!(
        joined.shared().system_prompt(),
        agents.append_to_system_prompt("You are an agent.")
    );
    assert_eq!(joined.shared().turn_guidance(), "Keep going.");
    assert_eq!(joined.shared().finish_review(), Some("Check it."));
    assert_ne!(joined.shared().digest(), policy.shared().digest());
    let other = Instructions::new("AGENTS.md", "Run the linter.").join_system_prompt(&policy);
    assert_ne!(
        other.shared().digest(),
        joined.shared().digest(),
        "the digest changes with the file's text"
    );
}
