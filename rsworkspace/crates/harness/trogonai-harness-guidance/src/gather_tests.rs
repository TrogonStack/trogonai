use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::check::Code;

fn lint_memory(fs: &MemoryFileSystem) -> Report {
    block_on(lint_workspace(
        fs,
        Path::new("/w"),
        &[],
        Options::default(),
        GatherLimits::default(),
    ))
    .expect("the workspace is readable")
}

fn codes(report: &Report) -> Vec<(String, Code)> {
    report
        .findings
        .iter()
        .map(|f| (f.path.display().to_string(), f.code))
        .collect()
}

#[test]
fn a_workspace_with_true_guidance_has_no_findings() {
    let fs = MemoryFileSystem::new()
        .with_file(
            "/w/AGENTS.md",
            "See [arch](ARCHITECTURE.md), edit `crates/a/src/lib.rs`, run `mise run build` and `cargo test -p a`.\n",
        )
        .with_file("/w/ARCHITECTURE.md", "x")
        .with_file("/w/mise.toml", "[tasks.build]\nrun = \"cargo build\"\n")
        .with_file("/w/Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n")
        .with_file("/w/crates/a/Cargo.toml", "[package]\nname = \"a\"\n")
        .with_file("/w/crates/a/src/lib.rs", "");
    let report = lint_memory(&fs);
    assert_eq!(codes(&report), []);
    assert_eq!(report.documents.len(), 1);
}

#[test]
fn stale_guidance_is_found_in_nested_files_and_skills() {
    let fs = MemoryFileSystem::new()
        .with_file(
            "/w/AGENTS.md",
            "Run `mise run components`. Build with `cargo build -p old-name`.\n",
        )
        .with_file("/w/mise.toml", "[tasks.build]\nrun = \"x\"\n")
        .with_file("/w/Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n")
        .with_file("/w/crates/a/Cargo.toml", "[package]\nname = \"a\"\n")
        .with_file("/w/crates/a/AGENTS.md", "Tests live in `crates/a/src/old.rs`.\n")
        .with_file("/w/crates/a/src/lib.rs", "")
        .with_file(
            "/w/.claude/skills/release/SKILL.md",
            "---\nname: release\n---\nFollow [the runbook](runbook.md).\n",
        );
    assert_eq!(
        codes(&lint_memory(&fs)),
        [
            (".claude/skills/release/SKILL.md".to_owned(), Code::BrokenLink),
            ("AGENTS.md".to_owned(), Code::MissingTask),
            ("AGENTS.md".to_owned(), Code::MissingCargoPackage),
            ("crates/a/AGENTS.md".to_owned(), Code::MissingPath),
        ]
    );
}

#[test]
fn ignored_directories_are_not_walked() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/.gitignore", "/vendor/\n")
        .with_file("/w/AGENTS.md", "ok\n")
        .with_file("/w/vendor/lib/AGENTS.md", "[x](missing.md)\n")
        .with_file("/w/node_modules/p/AGENTS.md", "[x](missing.md)\n");
    let report = lint_memory(&fs);
    assert_eq!(codes(&report), []);
    assert_eq!(report.documents.len(), 1);
}

#[test]
fn a_named_skill_directory_is_linted() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "ok\n")
        .with_file("/w/.agents/skills/x/SKILL.md", "[gone](gone.md)\n");
    let report = block_on(lint_workspace(
        &fs,
        Path::new("/w"),
        &[PathBuf::from("/w/.agents/skills/x")],
        Options::default(),
        GatherLimits::default(),
    ))
    .expect("readable");
    assert_eq!(
        codes(&report),
        [(".agents/skills/x/SKILL.md".to_owned(), Code::BrokenLink)]
    );
}

#[test]
fn file_tasks_count_as_mise_tasks() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "`mise run lint:fix`\n")
        .with_file("/w/mise-tasks/lint/fix.sh", "#!/bin/sh\n");
    assert_eq!(codes(&lint_memory(&fs)), []);
}

#[test]
fn a_wildcard_matches_within_one_segment() {
    assert!(wildcard("*", "anything"));
    assert!(wildcard("trogonai_*", "trogonai_harness"));
    assert!(!wildcard("trogonai_*", "other"));
}
