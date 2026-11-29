use std::collections::BTreeSet;

use super::*;
use crate::facts::Known;

fn facts(existing: &[&str], missing: &[&str]) -> WorkspaceFacts {
    WorkspaceFacts {
        existing: existing.iter().map(PathBuf::from).collect(),
        missing: missing.iter().map(PathBuf::from).collect(),
        ..WorkspaceFacts::default()
    }
}

fn codes(report: &Report) -> Vec<Code> {
    report.findings.iter().map(|f| f.code).collect()
}

#[test]
fn a_link_to_a_missing_file_is_a_broken_link() {
    let doc = Document::new(
        "docs/AGENTS.md",
        DocumentKind::Instructions,
        "[guide](guide.md) [ok](../README.md)\n",
    );
    let report = lint(
        &[doc],
        &facts(&["README.md", "docs"], &["docs/guide.md"]),
        Options::default(),
    );
    assert_eq!(codes(&report), [Code::BrokenLink]);
    assert_eq!(report.findings[0].at, Position { line: 1, column: 9 });
}

#[test]
fn a_path_under_an_existing_directory_that_is_gone_is_missing() {
    let doc = Document::new(
        "AGENTS.md",
        DocumentKind::Instructions,
        "Edit `crates/core/old.rs`, `docs/x.md` or `origin/main`.\n",
    );
    let existing = ["crates", "crates/core", "docs"];
    let missing = ["crates/core/old.rs", "docs/x.md", "origin/main"];
    let report = lint(&[doc], &facts(&existing, &missing), Options::default());
    assert_eq!(codes(&report), [Code::MissingPath]);
    assert_eq!(
        report.findings[0].hint.as_deref(),
        Some("`crates/core/` exists; the file may have moved or been renamed")
    );
}

#[test]
fn a_path_written_from_a_parent_directory_is_found() {
    let doc = Document::new(
        "rs/crates/AGENTS.md",
        DocumentKind::Instructions,
        "See `crates/acp/lib.rs`.\n",
    );
    let existing = ["rs", "rs/crates", "rs/crates/acp", "rs/crates/acp/lib.rs"];
    assert!(
        lint(&[doc], &facts(&existing, &[]), Options::default())
            .findings
            .is_empty()
    );
}

#[test]
fn a_missing_path_under_an_ignored_directory_is_a_build_output() {
    let doc = Document::new(
        "AGENTS.md",
        DocumentKind::Instructions,
        "Find it at `target/release/app`.\n",
    );
    let mut facts = facts(&["target", "target/release"], &["target/release/app"]);
    facts.ignored_names.insert("target".to_owned());
    assert!(lint(&[doc], &facts, Options::default()).findings.is_empty());
}

#[test]
fn an_undefined_mise_task_is_reported_and_an_unknown_set_is_not() {
    let doc = Document::new(
        "AGENTS.md",
        DocumentKind::Instructions,
        "Run `mise run components` then `mise run gone`.\n",
    );
    let mut known = facts(&[], &[]);
    known.mise_tasks = Known::Names(BTreeSet::from(["components".to_owned()]));
    let report = lint(std::slice::from_ref(&doc), &known, Options::default());
    assert_eq!(codes(&report), [Code::MissingTask]);
    assert!(report.findings[0].message.contains("`gone`"));
    assert!(lint(&[doc], &facts(&[], &[]), Options::default()).findings.is_empty());
}

#[test]
fn a_cargo_package_that_is_not_a_member_is_reported() {
    let doc = Document::new(
        "AGENTS.md",
        DocumentKind::Instructions,
        "```\ncargo build -p my-agent\ncargo test -p real\n```\n",
    );
    let mut known = facts(&[], &[]);
    known.cargo_packages = Known::Names(BTreeSet::from(["real".to_owned()]));
    assert_eq!(
        codes(&lint(&[doc], &known, Options::default())),
        [Code::MissingCargoPackage]
    );
}

#[test]
fn asking_for_a_manager_whose_lockfile_is_absent_conflicts_with_the_lockfile() {
    let doc = Document::new("AGENTS.md", DocumentKind::Instructions, "Always use pnpm.\n");
    let mut known = facts(&[], &[]);
    known
        .lockfiles
        .insert(PackageManager::Npm, "package-lock.json".to_owned());
    assert_eq!(
        codes(&lint(&[doc], &known, Options::default())),
        [Code::LockfileConflict]
    );
}

#[test]
fn two_files_asking_for_different_managers_conflict() {
    let a = Document::new("AGENTS.md", DocumentKind::Instructions, "Use pnpm.\n");
    let b = Document::new("web/AGENTS.md", DocumentKind::Instructions, "Use yarn here.\n");
    let report = lint(&[a, b], &facts(&[], &[]), Options::default());
    assert_eq!(
        codes(&report),
        [Code::ConflictingInstructions, Code::ConflictingInstructions]
    );
}

#[test]
fn an_instruction_file_past_the_limit_reports_the_first_line_it_loses() {
    let doc = Document::new("AGENTS.md", DocumentKind::Instructions, "aaaa\nbbbb\ncccc\n");
    let report = lint(
        &[doc],
        &facts(&[], &[]),
        Options {
            instruction_file_bytes: Some(7),
        },
    );
    assert_eq!(codes(&report), [Code::InstructionTruncated]);
    assert_eq!(report.findings[0].at.line, 2);
}

#[test]
fn a_configured_limit_replaces_the_default_and_off_disables_the_check() {
    let mut limits = Limits::default();
    limits.set(
        Name::ProjectInstructionFileBytes,
        trogonai_harness_config::Resolved {
            limit: Limit::Off,
            source: trogonai_harness_config::LimitSource::CommandLine,
        },
    );
    assert_eq!(Options::from_limits(&limits).instruction_file_bytes, None);
    assert_eq!(
        Options::default().instruction_file_bytes,
        Some(Name::ProjectInstructionFileBytes.default_bytes())
    );
}

#[test]
fn another_markdown_file_gets_reference_checks_but_no_size_or_precedence() {
    let doc = Document::new("docs/notes.md", DocumentKind::Other, "Use pnpm. [x](gone.md)\nbig\n");
    let report = lint(
        &[
            doc,
            Document::new("AGENTS.md", DocumentKind::Instructions, "Use yarn.\n"),
        ],
        &facts(&["docs"], &["docs/gone.md"]),
        Options {
            instruction_file_bytes: Some(1),
        },
    );
    assert_eq!(codes(&report), [Code::InstructionTruncated, Code::BrokenLink]);
}

#[test]
fn a_claude_md_without_an_agents_md_is_never_read() {
    let doc = Document::new("CLAUDE.md", DocumentKind::ForeignInstructions, "Be nice.\n");
    assert_eq!(
        codes(&lint(std::slice::from_ref(&doc), &facts(&[], &[]), Options::default())),
        [Code::UnreadInstructions]
    );
    assert!(
        lint(&[doc], &facts(&["AGENTS.md"], &[]), Options::default())
            .findings
            .is_empty()
    );
}
