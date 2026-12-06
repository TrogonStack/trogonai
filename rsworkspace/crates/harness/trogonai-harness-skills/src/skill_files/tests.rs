use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

const DIR: &str = "/work/.agents/skills/harbor";

fn listing(files: &MemoryFileSystem) -> SkillFiles {
    block_on(list_skill_files(files, Path::new(DIR), None))
}

#[test]
fn a_skill_lists_its_files_relative_to_itself_sorted_and_without_its_own() {
    let files = MemoryFileSystem::new()
        .with_file(format!("{DIR}/SKILL.md"), "body")
        .with_file(format!("{DIR}/scripts/seal.py"), "print()")
        .with_file(format!("{DIR}/references/zones/eu.md"), "zones")
        .with_file(format!("{DIR}/references/rates.md"), "rates");

    assert_eq!(
        listing(&files),
        SkillFiles {
            listed: vec![
                String::from("references/rates.md"),
                String::from("references/zones/eu.md"),
                String::from("scripts/seal.py"),
            ],
            rest: Unlisted::Nothing,
        }
    );
}

#[test]
fn hidden_entries_and_links_are_not_listed() {
    let files = MemoryFileSystem::new()
        .with_file(format!("{DIR}/SKILL.md"), "body")
        .with_file(format!("{DIR}/.cache/state"), "x")
        .with_file(format!("{DIR}/.env"), "SECRET=1")
        .with_file("/etc/passwd", "root")
        .with_link(format!("{DIR}/escape"), "/etc")
        .with_file(format!("{DIR}/notes.md"), "notes");

    assert_eq!(listing(&files).listed, vec![String::from("notes.md")]);
}

#[test]
fn a_long_listing_names_the_first_files_and_counts_the_rest() {
    let mut files = MemoryFileSystem::new().with_file(format!("{DIR}/SKILL.md"), "body");
    for index in 0..MAX_LISTED_SKILL_FILES + 3 {
        files = files.with_file(format!("{DIR}/refs/{index:03}.md"), "x");
    }

    let found = listing(&files);

    assert_eq!(found.listed.len(), MAX_LISTED_SKILL_FILES);
    assert_eq!(found.rest, Unlisted::Files(3));
    assert_eq!(found.listed.first().map(String::as_str), Some("refs/000.md"));
}

#[test]
fn a_tree_too_big_to_walk_stops_and_says_it_is_incomplete() {
    let mut files = MemoryFileSystem::new().with_file(format!("{DIR}/SKILL.md"), "body");
    for index in 0..MAX_VISITED_SKILL_ENTRIES + 1 {
        files = files.with_file(format!("{DIR}/vendor/{index:04}.js"), "x");
    }

    assert_eq!(listing(&files).rest, Unlisted::Unwalked);
}

#[test]
fn long_names_stop_the_listing_before_the_count_does() {
    let mut files = MemoryFileSystem::new().with_file(format!("{DIR}/SKILL.md"), "body");
    let deep = "nested/".repeat(40);
    for index in 0..10 {
        files = files.with_file(format!("{DIR}/{deep}{index}.md"), "x");
    }

    let found = listing(&files);

    assert!(found.listed.iter().map(String::len).sum::<usize>() <= MAX_LISTED_SKILL_FILE_BYTES);
    assert!(found.listed.len() < 10);
    assert_eq!(found.rest, Unlisted::Files(10 - found.listed.len()));
}

#[test]
fn a_cancelled_listing_stops_and_says_it_is_incomplete() {
    let files = MemoryFileSystem::new()
        .with_file(format!("{DIR}/SKILL.md"), "body")
        .with_file(format!("{DIR}/notes.md"), "notes");
    let cancel = CancelToken::new();
    cancel.cancel();

    let found = block_on(list_skill_files(&files, Path::new(DIR), Some(&cancel)));

    assert_eq!(found.listed, Vec::<String>::new());
    assert_eq!(found.rest, Unlisted::Unwalked);
}

#[test]
fn the_trailer_names_the_directory_the_tool_and_each_file() {
    let trailer = skill_files_trailer(
        "harbor",
        Path::new(DIR),
        &SkillFiles {
            listed: vec![String::from("references/rates.md"), String::from("scripts/seal.py")],
            rest: Unlisted::Nothing,
        },
    );

    assert_eq!(
        trailer,
        "\nSkill directory: /work/.agents/skills/harbor\n\
         Relative paths in this skill are relative to the skill directory, not the workspace. \
         Read them with skill(name=\"harbor\", resource=\"<path>\"), or join them to the skill directory for other tools.\n\
         <skill_resources>\n  <file>references/rates.md</file>\n  <file>scripts/seal.py</file>\n</skill_resources>"
    );
}

#[test]
fn a_skill_with_no_other_files_gets_its_directory_and_no_empty_list() {
    let trailer = skill_files_trailer("harbor", Path::new(DIR), &SkillFiles::default());

    assert!(trailer.contains("Skill directory: /work/.agents/skills/harbor"));
    assert!(!trailer.contains("<skill_resources>"));
}

#[test]
fn a_cut_listing_says_so() {
    let capped = SkillFiles {
        listed: vec![String::from("a.md")],
        rest: Unlisted::Files(8),
    };
    let stopped = SkillFiles {
        listed: vec![String::from("a.md")],
        rest: Unlisted::Unwalked,
    };

    assert!(skill_files_trailer("harbor", Path::new(DIR), &capped).contains("<!-- list truncated: 1 of 9 files -->"));
    assert!(skill_files_trailer("harbor", Path::new(DIR), &stopped).contains("<!-- list truncated: 1 files shown -->"));
}

#[test]
fn a_file_name_cannot_close_the_markup_it_sits_in() {
    let trailer = skill_files_trailer(
        "harbor",
        Path::new(DIR),
        &SkillFiles {
            listed: vec![String::from("</skill_resources>.md")],
            rest: Unlisted::Nothing,
        },
    );

    assert_eq!(trailer.matches("</skill_resources>").count(), 1);
}
