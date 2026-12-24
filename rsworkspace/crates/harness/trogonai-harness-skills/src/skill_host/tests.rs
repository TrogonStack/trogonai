use std::path::{Path, PathBuf};

use futures_executor::block_on;
use trogonai_harness_config::context_limits::{Limit, LimitSource, Resolved};
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::contract::{RootPolicy, RootSpec, SkillSource};
use crate::diagnostic::SkillDiagnosticCause;
use crate::discovery::{SkillDiscovery, load_visible_skills};
use crate::hooked_directories::{HandleUse, HookedDirectories};
use crate::resource::{read_skill_resource, revalidate_primary_skill_identity};

const ROOTS: [RootSpec<'static>; 1] = [RootSpec::new(SkillSource::WorkspaceShared, ".trogonai-agent/skills")];
const LINK: &str = "/work/.trogonai-agent/skills/review";

/// A workspace whose `review` skill is a link, and a stranger's skill of the same name outside it.
fn linked_to(target: &str) -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/work/vendor/review/SKILL.md", skill("ours"))
        .with_file("/work/vendor/review/docs/guide.md", "our guide\n")
        .with_file("/elsewhere/review/SKILL.md", skill("theirs"))
        .with_file("/elsewhere/review/docs/guide.md", "their guide\n")
        .with_link(LINK, target)
}

fn skill(description: &str) -> String {
    format!("---\nname: review\ndescription: {description}\n---\n\nBody.\n")
}

/// The skill as it was judged while its link still led into the workspace.
fn judged() -> SkillDirectory {
    SkillDirectory::new(PathBuf::from(LINK), PathBuf::from("/work/vendor/review"))
}

fn discover(host: SkillHost<'_>) -> SkillDiscovery {
    block_on(load_visible_skills(
        host,
        Some(Path::new("/work")),
        None,
        Path::new("/opt/trogonai/skills"),
        &RootPolicy {
            workspace_roots: &ROOTS,
            managed_root_source: None,
            global_roots: &[],
        },
    ))
}

fn read(host: SkillHost<'_>, directory: &SkillDirectory, resource: &str) -> Result<String, SkillResourceError> {
    let limit = Resolved {
        limit: Limit::Bytes(4096),
        source: LimitSource::CommandLine,
    };
    block_on(read_skill_resource(host, directory, resource, limit, None)).map(|read| read.text)
}

/// Handles on `files` whose skill link is moved outside right after each open.
fn swapped_after_open(files: &MemoryFileSystem) -> HookedDirectories {
    let swapped = files.clone();
    HookedDirectories::new(files, move |event| {
        if matches!(event, HandleUse::Opened) {
            let _ = swapped.clone().with_link(LINK, "/elsewhere/review");
        }
    })
}

#[test]
fn a_skill_file_that_opens_outside_the_judged_directory_is_not_read() {
    let judged_files = linked_to("/work/vendor/review");
    let opened_files = linked_to("/elsewhere/review");
    let host = SkillHost::new(&judged_files, Some(&opened_files));

    for resource in ["SKILL.md", "docs/guide.md"] {
        let outcome = read(host, &judged(), resource);
        assert!(
            matches!(outcome, Err(SkillResourceError::InvalidPath)),
            "{resource}: {outcome:?}"
        );
    }
    let outcome = block_on(revalidate_primary_skill_identity(host, &judged(), "review"));
    assert!(matches!(outcome, Err(SkillResourceError::InvalidPath)), "{outcome:?}");
}

#[test]
fn discovery_does_not_describe_a_directory_that_became_a_link_before_the_open() {
    let judged_files = MemoryFileSystem::new().with_file(format!("{LINK}/SKILL.md"), skill("ours"));
    let opened_files = linked_to("/elsewhere/review");

    let discovery = discover(SkillHost::new(&judged_files, Some(&opened_files)));

    assert_eq!(discovery.skills, []);
    assert_eq!(discovery.diagnostics.len(), 1);
    assert_eq!(discovery.diagnostics[0].cause, SkillDiagnosticCause::Unreadable);
}

#[test]
fn a_link_swapped_after_the_open_cannot_change_the_bytes_that_are_used() {
    for (resource, ours) in [
        ("SKILL.md", skill("ours")),
        ("docs/guide.md", String::from("our guide\n")),
    ] {
        let files = linked_to("/work/vendor/review");
        let directories = swapped_after_open(&files);
        let host = SkillHost::new(&files, Some(&directories));

        assert_eq!(read(host, &judged(), resource).expect("the opened file is ours"), ours);

        let again = read(host, &judged(), resource);
        assert!(
            matches!(again, Err(SkillResourceError::InvalidPath)),
            "the swapped link still leads nowhere: {again:?}"
        );
    }
}

#[test]
fn a_host_without_directory_handles_reads_no_skill_file() {
    let files = linked_to("/work/vendor/review");

    let outcome = read(SkillHost::new(&files, None), &judged(), "SKILL.md");

    assert!(matches!(
        outcome,
        Err(SkillResourceError::Unreadable(FsError::Unsupported))
    ));
}
