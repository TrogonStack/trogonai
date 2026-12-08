use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

const DIR: &str = "/work/.agents/skills/harbor";

fn listing(files: &MemoryFileSystem) -> SkillFiles {
    block_on(list_skill_files(files, Path::new(DIR), None)).expect("nothing cancels this listing")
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
fn vendored_trees_are_not_listed() {
    let files = MemoryFileSystem::new()
        .with_file(format!("{DIR}/SKILL.md"), "body")
        .with_file(format!("{DIR}/node_modules/left-pad/index.js"), "x")
        .with_file(format!("{DIR}/scripts/node_modules/a.js"), "x")
        .with_file(format!("{DIR}/scripts/__pycache__/seal.pyc"), "x")
        .with_file(format!("{DIR}/scripts/seal.py"), "print()");

    assert_eq!(
        listing(&files),
        SkillFiles {
            listed: vec![String::from("scripts/seal.py")],
            rest: Unlisted::Nothing,
        }
    );
}

/// Lists a skill whose `references/` and `scripts/` sit beside enough
/// `assets` files to fill the caps on their own.
fn listing_beside_assets(asset: impl Fn(usize) -> String) -> SkillFiles {
    let mut files = MemoryFileSystem::new()
        .with_file(format!("{DIR}/SKILL.md"), "body")
        .with_file(format!("{DIR}/references/rates.md"), "rates")
        .with_file(format!("{DIR}/scripts/seal.py"), "print()");
    for index in 0..MAX_LISTED_SKILL_FILES {
        files = files.with_file(format!("{DIR}/{}", asset(index)), "x");
    }
    listing(&files)
}

fn assert_own_files_listed(found: &SkillFiles) {
    assert!(found.listed.contains(&String::from("references/rates.md")), "{found:?}");
    assert!(found.listed.contains(&String::from("scripts/seal.py")), "{found:?}");
    assert_eq!(found.rest, Unlisted::Files(2));
}

#[test]
fn a_deep_tree_does_not_crowd_out_the_skills_own_files() {
    assert_own_files_listed(&listing_beside_assets(|index| format!("assets/data/{index:03}.csv")));
}

#[test]
fn a_wide_directory_does_not_crowd_out_the_skills_own_files() {
    assert_own_files_listed(&listing_beside_assets(|index| format!("assets/{index:03}.png")));
}

#[test]
fn an_unreadable_directory_leaves_the_listing_incomplete() {
    let files = MemoryFileSystem::new()
        .with_file(format!("{DIR}/SKILL.md"), "body")
        .with_file(format!("{DIR}/references/rates.md"), "rates")
        .with_file(format!("{DIR}/scripts/seal.py"), "print()")
        .with_refused(format!("{DIR}/scripts"));

    let found = listing(&files);

    assert_eq!(found.listed, vec![String::from("references/rates.md")]);
    assert_eq!(found.rest, Unlisted::Unwalked);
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
fn a_cancelled_listing_is_cancelled() {
    let files = MemoryFileSystem::new()
        .with_file(format!("{DIR}/SKILL.md"), "body")
        .with_file(format!("{DIR}/notes.md"), "notes");
    let cancel = CancelToken::new();
    cancel.cancel();

    let found = block_on(list_skill_files(&files, Path::new(DIR), Some(&cancel)));

    assert!(matches!(found, Err(SkillResourceError::Cancelled)), "{found:?}");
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
