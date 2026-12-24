use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::check::Code;

fn lint_memory(fs: &MemoryFileSystem) -> Report {
    lint_opening(fs, fs).expect("the workspace is readable")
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
        &fs,
        Path::new("/w"),
        &[PathBuf::from("/w/.agents/skills/x")],
        &SymlinkAuthorities::default(),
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

#[test]
fn skills_the_loader_would_skip_are_errors_with_the_loader_reason() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "ok\n")
        .with_file(
            "/w/.agents/skills/bad/SKILL.md",
            "---\nname: unclosed\ndescription: never closes\nbody\n",
        )
        .with_file("/w/.agents/skills/noname/SKILL.md", "---\nname: \"\"\n---\nbody\n")
        .with_file("/w/.agents/skills/good/SKILL.md", "---\nname: good\n---\nbody\n");
    let report = lint_memory(&fs);
    assert_eq!(
        codes(&report),
        [
            (".agents/skills/bad/SKILL.md".to_owned(), Code::InvalidSkill),
            (".agents/skills/noname/SKILL.md".to_owned(), Code::InvalidSkill),
        ]
    );
    assert!(report.has_errors());

    let text = crate::render::text(&report);
    assert!(
        text.contains(
            ".agents/skills/bad/SKILL.md:1:1: error[invalid-skill]: the agent skips this skill because its metadata is invalid (missing_closing_delimiter)"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            ".agents/skills/noname/SKILL.md:1:1: error[invalid-skill]: the agent skips this skill because its metadata is invalid (missing_name)"
        ),
        "{text}"
    );

    let json = crate::render::json(&report);
    assert_eq!(json["errors"], 2);
    assert_eq!(json["findings"][0]["path"], ".agents/skills/bad/SKILL.md");
    assert_eq!(json["findings"][0]["code"], "invalid-skill");
    assert_eq!(json["findings"][0]["severity"], "error");
    assert_eq!(json["findings"][1]["path"], ".agents/skills/noname/SKILL.md");
    assert_eq!(json["findings"][1]["code"], "invalid-skill");
}

#[test]
fn a_named_skill_file_the_loader_would_skip_is_an_error() {
    let fs = MemoryFileSystem::new().with_file("/w/.agents/skills/x/SKILL.md", "---\nname: x\n");
    let report = block_on(lint_workspace(
        &fs,
        &fs,
        Path::new("/w"),
        &[PathBuf::from("/w/.agents/skills/x/SKILL.md")],
        &SymlinkAuthorities::default(),
        Options::default(),
        GatherLimits::default(),
    ))
    .expect("readable");
    assert_eq!(
        codes(&report),
        [(".agents/skills/x/SKILL.md".to_owned(), Code::InvalidSkill)]
    );
}

#[test]
fn a_skill_file_that_is_a_link_is_an_error_because_the_loader_reads_only_regular_files() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/shared/SKILL.md", "---\nname: linked\n---\nbody\n")
        .with_directory("/w/.agents/skills/linked")
        .with_link("/w/.agents/skills/linked/SKILL.md", "/w/shared/SKILL.md");
    let report = lint_memory(&fs);
    assert_eq!(
        codes(&report),
        [(".agents/skills/linked/SKILL.md".to_owned(), Code::InvalidSkill)]
    );
    assert!(
        crate::render::text(&report).contains("SKILL.md is unreadable or not a regular file"),
        "{}",
        crate::render::text(&report)
    );

    let discovery = block_on(trogonai_harness_skills::load_visible_skills(
        trogonai_harness_skills::SkillHost::new(&fs, Some(&fs)),
        Some(Path::new("/w")),
        None,
        Path::new("/managed"),
        &trogonai_harness_skills::ROOT_POLICY,
    ));
    assert!(discovery.skills.is_empty(), "{discovery:?}");
    assert_eq!(
        discovery
            .diagnostics
            .iter()
            .map(|d| (d.path.clone(), d.cause))
            .collect::<Vec<_>>(),
        [(
            PathBuf::from("/w/.agents/skills/linked"),
            trogonai_harness_skills::SkillDiagnosticCause::Unreadable
        )]
    );
}

#[test]
fn a_dangling_skill_file_link_is_an_error_and_the_other_skills_are_still_reported() {
    let fs = MemoryFileSystem::new()
        .with_directory("/w/.agents/skills/dangling")
        .with_link("/w/.agents/skills/dangling/SKILL.md", "/w/gone/SKILL.md")
        .with_file("/w/.agents/skills/noname/SKILL.md", "---\nname: \"\"\n---\nbody\n");
    let report = lint_memory(&fs);
    assert_eq!(
        codes(&report),
        [
            (".agents/skills/dangling/SKILL.md".to_owned(), Code::InvalidSkill),
            (".agents/skills/noname/SKILL.md".to_owned(), Code::InvalidSkill),
        ]
    );
    assert!(
        crate::render::text(&report).contains(
            ".agents/skills/dangling/SKILL.md:1:1: error[invalid-skill]: the agent skips this skill because SKILL.md is unreadable or not a regular file"
        ),
        "{}",
        crate::render::text(&report)
    );
}

fn explicit(fs: &MemoryFileSystem, path: &str) -> Report {
    block_on(lint_workspace(
        fs,
        fs,
        Path::new("/w"),
        &[PathBuf::from(path)],
        &SymlinkAuthorities::default(),
        Options::default(),
        GatherLimits::default(),
    ))
    .expect("readable")
}

#[test]
fn a_named_directory_lints_only_the_skill_files_the_loader_reads() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/.agents/skills/x/SKILL.md", "---\nname: x\n---\n[gone](gone.md)\n")
        // The loader opens `<root>/<skill>/SKILL.md` and nothing deeper.
        .with_file("/w/.agents/skills/x/examples/SKILL.md", "---\nname: \"\"\n---\nbody\n")
        .with_file("/w/docs/sample/SKILL.md", "---\nname: \"\"\n---\nbody\n");
    let report = explicit(&fs, "/w");
    assert_eq!(report.documents.len(), 0, "{:?}", report.documents);

    let report = explicit(&fs, "/w/.agents/skills");
    assert_eq!(
        report
            .documents
            .iter()
            .map(|d| d.path.display().to_string())
            .collect::<Vec<_>>(),
        [".agents/skills/x/SKILL.md"]
    );
    assert_eq!(
        codes(&report),
        [(".agents/skills/x/SKILL.md".to_owned(), Code::BrokenLink)]
    );
}

#[test]
fn a_named_skill_file_the_loader_never_reads_is_unread_not_invalid() {
    let fs = MemoryFileSystem::new().with_file("/w/docs/sample/SKILL.md", "---\nname: \"\"\n---\nbody\n");
    let report = explicit(&fs, "/w/docs/sample/SKILL.md");
    assert_eq!(codes(&report), [("docs/sample/SKILL.md".to_owned(), Code::UnreadSkill)]);
    assert!(!report.has_errors());
    assert!(
        crate::render::text(&report).contains("warning[unread-skill]: the agent never reads this skill file"),
        "{}",
        crate::render::text(&report)
    );
}

#[test]
fn two_skills_with_one_name_are_both_reported_the_way_the_loader_treats_them() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/.agents/skills/release/SKILL.md", "---\nname: ship\n---\nbody\n")
        .with_file("/w/.claude/skills/ship/SKILL.md", "---\nname: ship\n---\nbody\n")
        .with_file("/w/.claude/skills/other/SKILL.md", "---\nname: other\n---\nbody\n");
    let report = lint_memory(&fs);
    assert_eq!(
        codes(&report),
        [
            (".agents/skills/release/SKILL.md".to_owned(), Code::DuplicateSkill),
            (".claude/skills/ship/SKILL.md".to_owned(), Code::DuplicateSkill),
        ]
    );
    assert!(!report.has_errors());
    let text = crate::render::text(&report);
    assert!(
        text.contains(
            ".agents/skills/release/SKILL.md:1:1: warning[duplicate-skill]: skill `ship` is also defined by `.claude/skills/ship/SKILL.md`; the agent keeps and lists every one, but a request by name matches none of them"
        ),
        "{text}"
    );
    assert!(text.contains("`.agents/skills/release/SKILL.md`; the agent"), "{text}");

    // The loader agrees: both are in its catalog and the name is ambiguous.
    let discovery = block_on(trogonai_harness_skills::load_visible_skills(
        trogonai_harness_skills::SkillHost::new(&fs, Some(&fs)),
        Some(Path::new("/w")),
        None,
        Path::new("/managed"),
        &trogonai_harness_skills::ROOT_POLICY,
    ));
    assert_eq!(
        trogonai_harness_skills::resolve_skill(&discovery.skills, "ship", None),
        trogonai_harness_skills::SkillResolution::AmbiguousName
    );
}

#[test]
fn a_skill_root_linked_to_another_is_not_a_duplicate_of_itself() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/.agents/skills/ship/SKILL.md", "---\nname: ship\n---\nbody\n")
        .with_link("/w/.claude/skills", "/w/.agents/skills");
    assert_eq!(codes(&lint_memory(&fs)), []);

    let discovery = block_on(trogonai_harness_skills::load_visible_skills(
        trogonai_harness_skills::SkillHost::new(&fs, Some(&fs)),
        Some(Path::new("/w")),
        None,
        Path::new("/managed"),
        &trogonai_harness_skills::ROOT_POLICY,
    ));
    assert_eq!(discovery.skills.len(), 1, "{discovery:?}");
}

#[test]
fn a_duplicate_is_reported_even_when_only_one_of_the_files_is_named() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/.agents/skills/ship/SKILL.md", "---\nname: ship\n---\nbody\n")
        .with_file("/w/skills/ship/SKILL.md", "---\nname: ship\n---\nbody\n");
    assert_eq!(
        codes(&explicit(&fs, "/w/skills/ship/SKILL.md")),
        [("skills/ship/SKILL.md".to_owned(), Code::DuplicateSkill)]
    );
}

#[test]
fn a_skill_named_through_dot_dot_is_judged_where_it_really_is() {
    let fs = MemoryFileSystem::new().with_file("/w/.agents/skills/x/SKILL.md", "---\nname: x\n");
    assert_eq!(
        codes(&explicit(&fs, "/w/docs/../.agents/skills/x/SKILL.md")),
        [(".agents/skills/x/SKILL.md".to_owned(), Code::InvalidSkill)]
    );
    assert_eq!(
        codes(&explicit(&fs, ".agents/skills/./x/../x/SKILL.md")),
        [(".agents/skills/x/SKILL.md".to_owned(), Code::InvalidSkill)]
    );
}

#[test]
fn a_path_that_climbs_out_of_the_workspace_is_refused() {
    let fs = MemoryFileSystem::new().with_file("/w/.agents/skills/x/SKILL.md", "---\nname: x\n---\nbody\n");
    let result = block_on(lint_workspace(
        &fs,
        &fs,
        Path::new("/w"),
        &[PathBuf::from("../w/.agents/skills/x/SKILL.md")],
        &SymlinkAuthorities::default(),
        Options::default(),
        GatherLimits::default(),
    ));
    assert!(matches!(result, Err(GatherError::OutsideWorkspace(_))), "{result:?}");
}

#[test]
fn a_skill_link_the_loader_refuses_is_not_a_duplicate() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/.agents/skills/ship/SKILL.md", "---\nname: ship\n---\nbody\n")
        .with_file("/elsewhere/ship/SKILL.md", "---\nname: ship\n---\nbody\n")
        .with_directory("/w/.claude/skills")
        .with_link("/w/.claude/skills/ship", "/elsewhere/ship");
    let discovery = block_on(trogonai_harness_skills::load_visible_skills(
        trogonai_harness_skills::SkillHost::new(&fs, Some(&fs)),
        Some(Path::new("/w")),
        None,
        Path::new("/managed"),
        &trogonai_harness_skills::ROOT_POLICY,
    ));
    assert_eq!(discovery.skills.len(), 1, "{discovery:?}");
    assert!(
        !codes(&lint_memory(&fs))
            .iter()
            .any(|(_, code)| *code == Code::DuplicateSkill),
        "{:?}",
        codes(&lint_memory(&fs))
    );
}

#[test]
fn a_skill_directory_linked_out_of_the_workspace_gets_the_loaders_reason() {
    let fs = MemoryFileSystem::new()
        .with_file("/elsewhere/ship/SKILL.md", skill("ship"))
        .with_directory("/w/.agents/skills")
        .with_link("/w/.agents/skills/ship", "/elsewhere/ship");
    let discovery = block_on(trogonai_harness_skills::load_visible_skills(
        trogonai_harness_skills::SkillHost::new(&fs, Some(&fs)),
        Some(Path::new("/w")),
        None,
        Path::new("/managed"),
        &trogonai_harness_skills::ROOT_POLICY,
    ));
    assert_eq!(
        discovery
            .diagnostics
            .iter()
            .map(|d| (d.path.clone(), d.cause))
            .collect::<Vec<_>>(),
        [(
            PathBuf::from("/w/.agents/skills/ship"),
            trogonai_harness_skills::SkillDiagnosticCause::LinkedCandidateUnavailable
        )]
    );
    let report = lint_memory(&fs);
    assert_eq!(
        codes(&report),
        [(".agents/skills/ship/SKILL.md".to_owned(), Code::InvalidSkill)]
    );
    assert!(
        crate::render::text(&report).contains("its linked skill directory could not be resolved"),
        "{}",
        crate::render::text(&report)
    );
}

fn skill(name: &str) -> String {
    format!("---\nname: {name}\n---\nbody\n")
}

fn duplicate_codes(report: &Report) -> Vec<String> {
    report
        .findings
        .iter()
        .filter(|f| f.code == Code::DuplicateSkill)
        .map(|f| f.path.display().to_string())
        .collect()
}

#[test]
fn a_duplicate_is_reported_under_every_spelling_of_a_skill_the_loader_keeps_once() {
    // `.claude/skills` is a link to `.agents/skills`: the loader keeps the
    // `.claude` spelling only, but naming the other spelling finds the same skill.
    let fs = MemoryFileSystem::new()
        .with_file("/w/.agents/skills/ship/SKILL.md", skill("ship"))
        .with_file("/w/skills/ship/SKILL.md", skill("ship"))
        .with_link("/w/.claude/skills", "/w/.agents/skills");
    assert_eq!(
        duplicate_codes(&explicit(&fs, "/w/.agents/skills/ship/SKILL.md")),
        [".agents/skills/ship/SKILL.md"]
    );
    assert_eq!(
        duplicate_codes(&explicit(&fs, "/w/.claude/skills/ship/SKILL.md")),
        [".claude/skills/ship/SKILL.md"]
    );
    // The other skill is the only peer, whichever spelling is asked about.
    let text = crate::render::text(&explicit(&fs, "/w/.agents/skills/ship/SKILL.md"));
    assert!(text.contains("is also defined by `skills/ship/SKILL.md`;"), "{text}");
}

#[test]
fn two_spellings_of_one_skill_are_not_duplicates_of_each_other_when_named() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/.agents/skills/ship/SKILL.md", skill("ship"))
        .with_link("/w/.claude/skills", "/w/.agents/skills");
    assert_eq!(
        duplicate_codes(&explicit(&fs, "/w/.agents/skills/ship/SKILL.md")),
        [] as [&str; 0]
    );
    assert_eq!(
        duplicate_codes(&explicit(&fs, "/w/.claude/skills/ship/SKILL.md")),
        [] as [&str; 0]
    );
}

#[test]
fn a_dot_dot_after_a_symlink_steps_up_from_where_the_link_points() {
    // `shortcut/..` is `.agents/skills`, not the workspace root.
    let fs = MemoryFileSystem::new()
        .with_file("/w/.agents/skills/x/SKILL.md", "---\nname: x\n")
        .with_link("/w/shortcut", "/w/.agents/skills/x");
    assert_eq!(
        codes(&explicit(&fs, "shortcut/../x/SKILL.md")),
        [(".agents/skills/x/SKILL.md".to_owned(), Code::InvalidSkill)]
    );
    assert_eq!(
        codes(&explicit(&fs, "/w/shortcut/../x/SKILL.md")),
        [(".agents/skills/x/SKILL.md".to_owned(), Code::InvalidSkill)]
    );
}

#[test]
fn a_dot_dot_inside_a_linked_skill_root_keeps_the_root_spelling() {
    // `.agents/skills` is a link to `shared`; stepping up from `a` is still
    // `.agents/skills`, the spelling the loader knows the file by.
    let fs = MemoryFileSystem::new()
        .with_file("/w/shared/a/SKILL.md", skill("a"))
        .with_file("/w/shared/b/SKILL.md", skill("b"))
        .with_link("/w/.agents/skills", "/w/shared");
    let authorities = SymlinkAuthorities::default();
    let bounds = block_on(Bounds::new(&fs, &fs, Path::new("/w"), &authorities));
    let relative = block_on(relative_to(
        &fs,
        &bounds,
        Path::new(".agents/skills/a/../b/SKILL.md"),
        GatherLimits::default().max_entries,
    ));
    assert_eq!(relative, Some(PathBuf::from(".agents/skills/b/SKILL.md")));
}

#[test]
fn a_dot_dot_after_a_link_that_leaves_the_workspace_is_refused() {
    let fs = MemoryFileSystem::new()
        .with_file("/outside/deep/SKILL.md", skill("x"))
        .with_file("/outside/SKILL.md", skill("x"))
        .with_link("/w/out", "/outside/deep");
    let result = block_on(lint_workspace(
        &fs,
        &fs,
        Path::new("/w"),
        &[PathBuf::from("out/../SKILL.md")],
        &SymlinkAuthorities::default(),
        Options::default(),
        GatherLimits::default(),
    ));
    assert!(matches!(result, Err(GatherError::OutsideWorkspace(_))), "{result:?}");
}

#[test]
fn a_catalog_longer_than_the_walk_budget_reports_no_duplicates() {
    let mut fs = MemoryFileSystem::new();
    for index in 0..5 {
        fs = fs.with_file(format!("/w/skills/s{index}/SKILL.md"), skill("same"));
    }
    let run = |limits| {
        block_on(lint_workspace(
            &fs,
            &fs,
            Path::new("/w"),
            &[],
            &SymlinkAuthorities::default(),
            Options::default(),
            limits,
        ))
        .expect("readable")
    };
    assert_eq!(duplicate_codes(&run(GatherLimits::default())).len(), 5);
    let tight = run(GatherLimits {
        max_entries: 3,
        ..GatherLimits::default()
    });
    assert_eq!(duplicate_codes(&tight), [] as [&str; 0]);
}

fn incomplete(report: &Report) -> Vec<(String, String)> {
    report
        .findings
        .iter()
        .filter(|f| f.code == Code::IncompleteSkillCheck)
        .map(|f| (f.path.display().to_string(), f.message.clone()))
        .collect()
}

#[test]
fn a_default_run_that_stops_listing_skills_fails_and_says_where() {
    let mut fs = MemoryFileSystem::new();
    for index in 0..5 {
        fs = fs.with_file(format!("/w/skills/s{index}/SKILL.md"), skill(&format!("s{index}")));
    }
    let run = |limits| {
        block_on(lint_workspace(
            &fs,
            &fs,
            Path::new("/w"),
            &[],
            &SymlinkAuthorities::default(),
            Options::default(),
            limits,
        ))
        .expect("readable")
    };
    let whole = run(GatherLimits::default());
    assert!(!whole.has_errors(), "{whole:?}");
    assert_eq!(whole.documents.len(), 5);

    // Exactly as many entries as the budget is a whole listing.
    let exact = run(GatherLimits {
        max_entries: 5,
        ..GatherLimits::default()
    });
    assert_eq!(incomplete(&exact), []);
    assert_eq!(exact.documents.len(), 5);

    let tight = run(GatherLimits {
        max_entries: 3,
        ..GatherLimits::default()
    });
    assert_eq!(tight.documents.len(), 3);
    let found = incomplete(&tight);
    assert_eq!(found.len(), 1, "{tight:?}");
    assert_eq!(found[0].0, "skills");
    assert!(found[0].1.contains("more than 3 entries"), "{}", found[0].1);
    assert!(found[0].1.contains("were not checked"), "{}", found[0].1);
    assert!(tight.has_errors());
    let text = crate::render::text(&tight);
    assert!(text.contains("skills:1:1: error[incomplete-skill-check]"), "{text}");
}

#[test]
fn a_named_skill_run_that_cannot_list_every_skill_says_duplicates_went_unchecked() {
    let mut fs = MemoryFileSystem::new();
    for index in 0..5 {
        fs = fs.with_file(format!("/w/skills/s{index}/SKILL.md"), skill("same"));
    }
    let report = block_on(lint_workspace(
        &fs,
        &fs,
        Path::new("/w"),
        &[PathBuf::from("skills/s0/SKILL.md")],
        &SymlinkAuthorities::default(),
        Options::default(),
        GatherLimits {
            max_entries: 3,
            ..GatherLimits::default()
        },
    ))
    .expect("readable");
    let found = incomplete(&report);
    assert_eq!(found.len(), 1, "{report:?}");
    assert!(found[0].1.contains("duplicate name"), "{}", found[0].1);
    assert!(!found[0].1.contains("were not checked"), "{}", found[0].1);
}

fn named(fs: &MemoryFileSystem, path: &str) -> Result<Report, GatherError> {
    block_on(lint_workspace(
        fs,
        fs,
        Path::new("/w"),
        &[PathBuf::from(path)],
        &SymlinkAuthorities::default(),
        Options::default(),
        GatherLimits::default(),
    ))
}

#[test]
fn a_named_path_through_a_link_out_of_the_workspace_is_refused() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "# Rules\n")
        .with_file("/outside/AGENTS.md", "# Elsewhere\n")
        .with_link("/w/link", "/outside")
        .with_link("/w/escape.md", "/outside/AGENTS.md")
        .with_link("/w/docs/AGENTS.md", "/outside/AGENTS.md");
    for path in [
        "link/AGENTS.md",
        "/w/link/AGENTS.md",
        "link",
        "escape.md",
        "docs/AGENTS.md",
        "/w/docs/AGENTS.md",
        "link/missing.md",
    ] {
        let result = named(&fs, path);
        assert!(
            matches!(result, Err(GatherError::OutsideWorkspace(_))),
            "{path}: {result:?}"
        );
    }
}

#[test]
fn a_link_out_of_the_workspace_after_a_dot_dot_is_refused() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/docs/README.md", "# Docs\n")
        .with_file("/outside/AGENTS.md", "# Elsewhere\n")
        .with_link("/w/link", "/outside")
        .with_link("/w/escape.md", "/outside/AGENTS.md");
    for path in [
        "docs/../link/AGENTS.md",
        "/w/docs/../link/AGENTS.md",
        "docs/../escape.md",
        "docs/./../escape.md",
    ] {
        let result = named(&fs, path);
        assert!(
            matches!(result, Err(GatherError::OutsideWorkspace(_))),
            "{path}: {result:?}"
        );
    }
}

#[test]
fn a_named_path_through_a_link_that_stays_in_the_workspace_is_read() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/docs/AGENTS.md", "# Rules\n")
        .with_link("/w/alias", "/w/docs")
        .with_link("/w/rules.md", "/w/docs/AGENTS.md");
    for path in ["alias/AGENTS.md", "docs/../alias/AGENTS.md", "/w/alias/AGENTS.md"] {
        let report = named(&fs, path).unwrap_or_else(|error| panic!("{path}: {error}"));
        assert_eq!(report.documents.len(), 1, "{path}: {report:?}");
    }
    let report = named(&fs, "rules.md").expect("a link inside the workspace is read");
    assert_eq!(report.documents.len(), 1);
}

#[test]
fn a_name_shared_by_many_skills_lists_a_bounded_number_of_peers() {
    let mut fs = MemoryFileSystem::new();
    for index in 0..12 {
        fs = fs.with_file(format!("/w/skills/s{index:02}/SKILL.md"), skill("same"));
    }
    let (_, facts) = block_on(gather(
        &fs,
        &fs,
        Path::new("/w"),
        &[],
        &SymlinkAuthorities::default(),
        GatherLimits::default(),
    ))
    .expect("readable");
    assert_eq!(facts.duplicate_skills.len(), 12);
    for duplicate in facts.duplicate_skills.values() {
        assert_eq!(duplicate.others.len(), crate::constants::MAX_LISTED_DUPLICATES);
        assert_eq!(duplicate.omitted, 12 - 1 - crate::constants::MAX_LISTED_DUPLICATES);
    }
    let text = crate::render::text(&lint_memory(&fs));
    assert!(text.contains(" and 3 more;"), "{text}");
}

#[test]
fn a_peer_path_with_control_characters_is_escaped_in_the_report() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/skills/a/SKILL.md", skill("same"))
        .with_file("/w/skills/b\nforged: error[x]/SKILL.md", skill("same"));
    let text = crate::render::text(&explicit(&fs, "/w/skills/a/SKILL.md"));
    assert!(text.contains("b\\u{a}forged: error[x]/SKILL.md"), "{text}");
    assert!(!text.contains("b\nforged"), "{text}");
}

fn report_codes(report: &Report, code: Code) -> Vec<String> {
    report
        .findings
        .iter()
        .filter(|f| f.code == code)
        .map(|f| f.path.display().to_string())
        .collect()
}

#[test]
fn walked_guidance_files_that_link_out_of_the_workspace_are_not_read() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "# Rules\n")
        .with_file("/w/notes/AGENTS.md", "# Inside\n")
        .with_file("/outside/AGENTS.md", "[gone](missing.md)\n")
        .with_file("/outside/tree/AGENTS.md", "[gone](missing.md)\n")
        .with_link("/w/docs/AGENTS.md", "/outside/AGENTS.md")
        .with_link("/w/vendor", "/outside/tree");
    let report = lint_memory(&fs);
    let read: Vec<String> = report.documents.iter().map(|d| d.path.display().to_string()).collect();
    assert_eq!(read, ["AGENTS.md", "notes/AGENTS.md"], "{report:?}");
    assert_eq!(report_codes(&report, Code::OutsideWorkspace), ["docs/AGENTS.md"]);
    assert_eq!(report_codes(&report, Code::BrokenLink), [] as [&str; 0]);
    assert!(!report.has_errors(), "{report:?}");

    let named = named(&fs, "docs").expect("the directory itself is inside");
    assert_eq!(named.documents.len(), 0, "{named:?}");
    assert_eq!(report_codes(&named, Code::OutsideWorkspace), ["docs/AGENTS.md"]);
}

#[test]
fn a_walk_that_stops_at_its_budget_fails_and_says_where() {
    let mut fs = MemoryFileSystem::new().with_file("/w/AGENTS.md", "# Rules\n");
    for index in 0..4 {
        fs = fs.with_file(format!("/w/pkg/f{index}.txt"), "");
    }
    let run = |max_entries| {
        block_on(lint_workspace(
            &fs,
            &fs,
            Path::new("/w"),
            &[],
            &SymlinkAuthorities::default(),
            Options::default(),
            GatherLimits {
                max_entries,
                ..GatherLimits::default()
            },
        ))
        .expect("readable")
    };
    // `AGENTS.md`, `pkg` and its four files: six entries is a whole walk.
    let exact = run(6);
    assert_eq!(report_codes(&exact, Code::IncompleteGuidanceCheck), [] as [&str; 0]);
    assert!(!exact.has_errors(), "{exact:?}");

    let tight = run(4);
    assert_eq!(
        report_codes(&tight, Code::IncompleteGuidanceCheck),
        ["pkg"],
        "{tight:?}"
    );
    assert!(tight.has_errors());
    let text = crate::render::text(&tight);
    assert!(text.contains("pkg:1:1: error[incomplete-guidance-check]"), "{text}");
    assert!(text.contains("more than 4 entries"), "{text}");

    let named = block_on(lint_workspace(
        &fs,
        &fs,
        Path::new("/w"),
        &[PathBuf::from("pkg")],
        &SymlinkAuthorities::default(),
        Options::default(),
        GatherLimits {
            max_entries: 2,
            ..GatherLimits::default()
        },
    ))
    .expect("readable");
    assert_eq!(
        report_codes(&named, Code::IncompleteGuidanceCheck),
        ["pkg"],
        "{named:?}"
    );
}

#[test]
fn a_skill_linked_into_an_authorized_directory_is_linted_the_way_the_loader_loads_it() {
    let fs = MemoryFileSystem::new()
        .with_file(
            "/shared/ship/SKILL.md",
            "---\nname: ship\ndescription: ships\n---\nbody\n",
        )
        .with_directory("/w/.agents/skills")
        .with_link("/w/.agents/skills/ship", "/shared/ship");
    let authorized = SymlinkAuthorities::from_directories([PathBuf::from("/shared")]);
    let loaded = |authorities: &SymlinkAuthorities| {
        block_on(trogonai_harness_skills::load_visible_skills_with_authorities(
            trogonai_harness_skills::SkillHost::new(&fs, Some(&fs)),
            Some(Path::new("/w")),
            None,
            Path::new("/managed"),
            &trogonai_harness_skills::ROOT_POLICY,
            authorities,
        ))
        .skills
        .len()
    };
    let run = |explicit: &[PathBuf], authorities: &SymlinkAuthorities| {
        block_on(lint_workspace(
            &fs,
            &fs,
            Path::new("/w"),
            explicit,
            authorities,
            Options::default(),
            GatherLimits::default(),
        ))
    };
    let named = [PathBuf::from(".agents/skills/ship/SKILL.md")];

    // Authorized: the loader loads it, and lint checks it named or not.
    assert_eq!(loaded(&authorized), 1);
    for explicit in [&[][..], &named[..]] {
        let report = run(explicit, &authorized).expect("readable");
        assert_eq!(report.documents.len(), 1, "{report:?}");
        assert!(report.findings.is_empty(), "{report:?}");
    }

    // Not authorized: the loader skips it, a default run says why, and a
    // named run refuses the path.
    assert_eq!(loaded(&SymlinkAuthorities::default()), 0);
    let report = run(&[], &SymlinkAuthorities::default()).expect("readable");
    assert_eq!(
        report_codes(&report, Code::InvalidSkill),
        [".agents/skills/ship/SKILL.md"],
        "{report:?}"
    );
    assert!(report.findings[0].message.contains("authorized"), "{report:?}");
    let refused = run(&named, &SymlinkAuthorities::default());
    assert!(matches!(refused, Err(GatherError::OutsideWorkspace(_))), "{refused:?}");

    // Authorities never widen what an instruction file may read.
    let outside = MemoryFileSystem::new()
        .with_file("/shared/AGENTS.md", "# Elsewhere\n")
        .with_link("/w/AGENTS.md", "/shared/AGENTS.md");
    let result = block_on(lint_workspace(
        &outside,
        &outside,
        Path::new("/w"),
        &[PathBuf::from("AGENTS.md")],
        &authorized,
        Options::default(),
        GatherLimits::default(),
    ));
    assert!(matches!(result, Err(GatherError::OutsideWorkspace(_))), "{result:?}");
}

fn gather_from(fs: &MemoryFileSystem, explicit: &[PathBuf], limits: GatherLimits) -> WorkspaceFacts {
    block_on(gather(
        fs,
        fs,
        Path::new("/w"),
        explicit,
        &SymlinkAuthorities::default(),
        limits,
    ))
    .expect("readable")
    .1
}

#[test]
fn a_walk_that_stops_at_its_depth_limit_fails_and_says_where() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "# Rules\n")
        .with_file("/w/a/b/AGENTS.md", "# Two deep\n")
        .with_file("/w/a/b/c/AGENTS.md", "[gone](missing.md)\n");
    let run = |explicit: &[PathBuf], max_depth| {
        block_on(lint_workspace(
            &fs,
            &fs,
            Path::new("/w"),
            explicit,
            &SymlinkAuthorities::default(),
            Options::default(),
            GatherLimits {
                max_depth,
                ..GatherLimits::default()
            },
        ))
        .expect("readable")
    };
    // `a/b/c` is three levels below the root: a limit of three walks it.
    let whole = run(&[], 3);
    assert_eq!(report_codes(&whole, Code::IncompleteGuidanceCheck), [] as [&str; 0]);
    assert_eq!(whole.documents.len(), 3, "{whole:?}");

    let cut = run(&[], 2);
    assert_eq!(cut.documents.len(), 2, "{cut:?}");
    assert_eq!(report_codes(&cut, Code::IncompleteGuidanceCheck), ["a/b/c"], "{cut:?}");
    assert!(cut.has_errors());
    let text = crate::render::text(&cut);
    assert!(text.contains("a/b/c:1:1: error[incomplete-guidance-check]"), "{text}");
    assert!(text.contains("more than 2 levels deep"), "{text}");

    // Naming the directory the walk did not enter checks it.
    let named = run(&[PathBuf::from("a/b/c")], 2);
    assert_eq!(named.documents.len(), 1, "{named:?}");
    assert_eq!(report_codes(&named, Code::IncompleteGuidanceCheck), [] as [&str; 0]);
}

#[test]
fn an_instruction_link_out_of_its_own_directory_is_not_read_as_the_agent_does_not_load_it() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/other/AGENTS.md", "# Other\n")
        .with_file("/w/same/RULES.md", "# Same\n")
        .with_file("/w/shared/RULES.md", "[gone](missing.md)\n")
        .with_link("/w/docs/AGENTS.md", "/w/shared/RULES.md")
        .with_link("/w/same/AGENTS.md", "/w/same/RULES.md");
    // The agent's own rule: a link is followed only into its own directory.
    for (path, followed) in [("/w/docs/AGENTS.md", false), ("/w/same/AGENTS.md", true)] {
        let target = block_on(contained_link_target(&fs, Path::new(path), None));
        assert_eq!(target.is_some(), followed, "{path}");
    }

    let report = lint_memory(&fs);
    let read: Vec<String> = report.documents.iter().map(|d| d.path.display().to_string()).collect();
    assert_eq!(read, ["other/AGENTS.md", "same/AGENTS.md"], "{report:?}");
    assert_eq!(
        report_codes(&report, Code::UnloadedInstructions),
        ["docs/AGENTS.md"],
        "{report:?}"
    );
    assert_eq!(report_codes(&report, Code::BrokenLink), [] as [&str; 0]);

    let named = named(&fs, "docs/AGENTS.md").expect("the link is inside the workspace");
    assert_eq!(named.documents.len(), 0, "{named:?}");
    assert_eq!(report_codes(&named, Code::UnloadedInstructions), ["docs/AGENTS.md"]);
}

#[test]
fn a_named_skill_path_that_steps_up_out_of_an_authorized_link_is_judged_where_it_resolves() {
    let fs = MemoryFileSystem::new()
        .with_file("/shared/ship/SKILL.md", skill("ship"))
        .with_file("/shared/other/SKILL.md", skill("other"))
        .with_directory("/w/.agents/skills")
        .with_link("/w/.agents/skills/ship", "/shared/ship");
    let authorized = SymlinkAuthorities::from_directories([PathBuf::from("/shared")]);
    let run = |path: &str, authorities: &SymlinkAuthorities| {
        block_on(lint_workspace(
            &fs,
            &fs,
            Path::new("/w"),
            &[PathBuf::from(path)],
            authorities,
            Options::default(),
            GatherLimits::default(),
        ))
    };

    // `ship/..` is `/shared`, so this is the skill the loader loads as
    // `.agents/skills/ship`, and lint checks it under that name.
    let back = ".agents/skills/ship/../ship/SKILL.md";
    let report = run(back, &authorized).unwrap_or_else(|error| panic!("{back}: {error}"));
    let read: Vec<String> = report.documents.iter().map(|d| d.path.display().to_string()).collect();
    assert_eq!(read, [".agents/skills/ship/SKILL.md"], "{report:?}");

    // The loader never loads `/shared/other`: no link under a skill root
    // leads there.
    let sideways = ".agents/skills/ship/../other/SKILL.md";
    let refused = run(sideways, &authorized);
    assert!(matches!(refused, Err(GatherError::OutsideWorkspace(_))), "{refused:?}");

    // Without the authority the loader skips the linked skill too.
    let refused = run(back, &SymlinkAuthorities::default());
    assert!(matches!(refused, Err(GatherError::OutsideWorkspace(_))), "{refused:?}");
}

#[test]
fn package_and_mise_walks_do_not_follow_links_out_of_the_workspace() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "Run `npm run build` and `mise run deploy`.\n")
        .with_file("/w/package.json", "{\"scripts\": {\"build\": \"x\"}}\n")
        .with_file("/w/mise.toml", "[tasks.build]\nrun = \"x\"\n")
        .with_file("/w/mise-tasks/lint", "")
        .with_file("/outside/pkg/package.json", "{\"scripts\": {\"build\": \"x\"}}\n")
        .with_file("/outside/package.json", "{\"scripts\": {\"build\": \"x\"}}\n")
        .with_file("/outside/tasks/deploy", "")
        .with_link("/w/vendor", "/outside/pkg")
        .with_link("/w/app/package.json", "/outside/package.json")
        .with_link("/w/mise-tasks/more", "/outside/tasks")
        .with_link("/w/.mise/tasks", "/outside/tasks");
    // The default run, and a named run that walks for manifests on its own.
    for explicit in [&[][..], &[PathBuf::from("AGENTS.md")][..]] {
        let facts = gather_from(&fs, explicit, GatherLimits::default());
        let manifests: Vec<String> = facts
            .package_scripts
            .keys()
            .map(|dir| dir.display().to_string())
            .collect();
        // The linked manifest is found but not read; the linked directory is not walked.
        assert_eq!(manifests, ["", "app"], "{explicit:?}: {facts:?}");
        assert_eq!(
            facts.package_scripts.get(Path::new("app")),
            Some(&Known::Unknown),
            "{explicit:?}"
        );
        // Nor are the linked task directories, so any task may be defined there.
        assert_eq!(facts.mise_tasks, Known::Unknown, "{explicit:?}");
    }
}

/// Guidance naming a task that the inline `[tasks.build]` does not define.
fn deploy_workspace() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "Run `mise run deploy`.\n")
        .with_file("/w/mise.toml", "[tasks.build]\nrun = \"x\"\n")
}

#[test]
fn a_task_in_a_task_directory_linked_out_of_the_workspace_is_not_missing() {
    let fs = deploy_workspace()
        .with_file("/outside/tasks/deploy", "")
        .with_link("/w/mise-tasks", "/outside/tasks");
    assert_eq!(codes(&lint_memory(&fs)), []);
}

#[test]
fn a_task_directory_that_is_there_but_not_walked_leaves_the_tasks_unknown() {
    let linked_below = deploy_workspace()
        .with_file("/w/mise-tasks/lint", "")
        .with_file("/outside/tasks/deploy", "")
        .with_link("/w/mise-tasks/more", "/outside/tasks");
    let unlistable = deploy_workspace()
        .with_file("/w/mise-tasks/deploy", "")
        .with_refused("/w/mise-tasks");
    let unlistable_below = deploy_workspace()
        .with_file("/w/mise-tasks/lint", "")
        .with_file("/w/mise-tasks/more/deploy", "")
        .with_refused("/w/mise-tasks/more");
    for (case, fs) in [
        ("linked below", linked_below),
        ("unlistable", unlistable),
        ("unlistable below", unlistable_below),
    ] {
        let facts = gather_from(&fs, &[], GatherLimits::default());
        assert_eq!(facts.mise_tasks, Known::Unknown, "{case}");
    }
}

#[test]
fn a_task_directory_that_is_not_there_hides_no_task() {
    let absent = deploy_workspace();
    let a_file = deploy_workspace().with_file("/w/mise-tasks", "");
    let dangling = deploy_workspace().with_link("/w/mise-tasks", "/outside/gone");
    let dangling_below = deploy_workspace()
        .with_file("/w/mise-tasks/build", "")
        .with_link("/w/mise-tasks/more", "/outside/gone");
    // Nothing is at `mise/tasks`, though its parent leads outside.
    let parent_linked_out = deploy_workspace()
        .with_file("/outside/mise/notes", "")
        .with_link("/w/mise", "/outside/mise");
    for (case, fs) in [
        ("absent", absent),
        ("a file", a_file),
        ("dangling", dangling),
        ("dangling below", dangling_below),
        ("parent linked out", parent_linked_out),
    ] {
        let facts = gather_from(&fs, &[], GatherLimits::default());
        assert_eq!(facts.mise_tasks, Known::Names(["build".to_owned()].into()), "{case}");
    }
}

#[test]
fn a_walk_refuses_a_start_directory_that_links_out_of_the_workspace() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "x")
        .with_file("/w/inside/a.md", "x")
        .with_file("/outside/tasks/deploy", "")
        .with_link("/w/tasks", "/outside/tasks")
        .with_link("/w/same", "/w/inside");
    let authorities = SymlinkAuthorities::default();
    let skipped = BTreeSet::new();
    let limits = GatherLimits::default();
    block_on(async {
        let bounds = Bounds::new(&fs, &fs, Path::new("/w"), &authorities).await;
        let mut walker = Walker::new(&fs, Path::new("/w"), &skipped, limits, &bounds);

        let refused = walker.files_under(Path::new("tasks")).await;
        assert!(matches!(refused, Err(FsError::PermissionDenied(_))), "{refused:?}");
        assert_eq!(walker.budget, limits.max_entries, "a refused start spends nothing");

        // A link that stays inside is walked, as is the root itself.
        let inside = walker.files_under(Path::new("same")).await.expect("inside link");
        assert_eq!(inside, [PathBuf::from("same/a.md")]);
        assert!(walker.files_under(Path::new("")).await.is_ok());
    });
}

fn named_run(fs: &MemoryFileSystem, limits: GatherLimits) -> Report {
    block_on(lint_workspace(
        fs,
        fs,
        Path::new("/w"),
        &[PathBuf::from("AGENTS.md")],
        &SymlinkAuthorities::default(),
        Options::default(),
        limits,
    ))
    .expect("readable")
}

#[test]
fn a_named_runs_manifest_walk_that_stops_short_fails_and_says_where() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "Run `npm run build`.\n")
        .with_file("/w/app/web/package.json", "{\"scripts\": {\"build\": \"x\"}}\n");
    let depth = |max_depth| GatherLimits {
        max_depth,
        ..GatherLimits::default()
    };
    let whole = named_run(&fs, depth(2));
    assert_eq!(report_codes(&whole, Code::IncompleteGuidanceCheck), [] as [&str; 0]);

    let cut = named_run(&fs, depth(1));
    assert_eq!(
        report_codes(&cut, Code::IncompleteGuidanceCheck),
        ["app/web"],
        "{cut:?}"
    );
    let text = crate::render::text(&cut);
    assert!(
        text.contains(
            "more than 1 levels deep, the deepest one run walks; `package.json` files from here on were not read"
        ),
        "{text}"
    );
}

#[test]
fn a_named_runs_mise_task_walk_that_stops_short_fails_and_says_where() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "Run `mise run lint:fix`.\n")
        .with_file("/w/mise-tasks/a.sh", "#!/bin/sh\n")
        .with_file("/w/mise-tasks/b.sh", "#!/bin/sh\n")
        .with_file("/w/mise-tasks/lint/fix.sh", "#!/bin/sh\n");
    let entries = |max_entries| GatherLimits {
        max_entries,
        ..GatherLimits::default()
    };
    // `a.sh`, `b.sh`, `lint` and `lint/fix.sh`: four entries is a whole walk.
    let whole = named_run(&fs, entries(4));
    assert_eq!(report_codes(&whole, Code::IncompleteGuidanceCheck), [] as [&str; 0]);
    assert!(!whole.has_errors(), "{whole:?}");

    let cut = named_run(&fs, entries(2));
    assert_eq!(
        report_codes(&cut, Code::IncompleteGuidanceCheck),
        ["mise-tasks"],
        "{cut:?}"
    );
    let text = crate::render::text(&cut);
    assert!(
        text.contains("more than 2 entries, the most one run walks; mise task files from here on were not read"),
        "{text}"
    );
}

#[test]
fn a_walk_enters_a_linked_directory_that_stays_inside_the_workspace() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/docs/AGENTS.md", "# Docs\n")
        .with_link("/w/alias", "/w/docs")
        .with_link("/w/away", "/outside")
        .with_file("/outside/AGENTS.md", "# Elsewhere\n");
    let report = lint_memory(&fs);
    let read: Vec<String> = report.documents.iter().map(|d| d.path.display().to_string()).collect();
    assert_eq!(read, ["alias/AGENTS.md", "docs/AGENTS.md"], "{report:?}");
}

/// Lints with `by_name` answering the checks made on names and `at_open`
/// opening the files, the way a link changed between the two looks to lint.
fn lint_opening(by_name: &MemoryFileSystem, at_open: &MemoryFileSystem) -> Result<Report, GatherError> {
    block_on(lint_workspace(
        by_name,
        at_open,
        Path::new("/w"),
        &[],
        &SymlinkAuthorities::default(),
        Options::default(),
        GatherLimits::default(),
    ))
}

#[test]
fn an_instruction_file_swapped_for_a_link_before_the_open_is_judged_as_opened() {
    let by_name = MemoryFileSystem::new().with_file("/w/docs/AGENTS.md", "ok\n");
    let elsewhere = MemoryFileSystem::new()
        .with_file("/w/shared/RULES.md", "[gone](missing.md)\n")
        .with_link("/w/docs/AGENTS.md", "/w/shared/RULES.md");
    let report = lint_opening(&by_name, &elsewhere).expect("readable");
    assert_eq!(report.documents.len(), 0, "{report:?}");
    assert_eq!(
        codes(&report),
        [("docs/AGENTS.md".to_owned(), Code::UnloadedInstructions)]
    );

    // A link into its own directory is one the loader follows.
    let beside = MemoryFileSystem::new()
        .with_file("/w/docs/RULES.md", "[gone](missing.md)\n")
        .with_link("/w/docs/AGENTS.md", "/w/docs/RULES.md");
    let report = lint_opening(&by_name, &beside).expect("readable");
    assert_eq!(codes(&report), [("docs/AGENTS.md".to_owned(), Code::BrokenLink)]);
}

#[test]
fn a_link_swapped_after_the_open_does_not_change_the_bytes_read() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/shown.md", "shown\n")
        .with_file("/outside/secret.md", "secret\n")
        .with_link("/w/CLAUDE.md", "/w/shown.md");
    let authorities = SymlinkAuthorities::default();
    let bounds = block_on(Bounds::new(&fs, &fs, Path::new("/w"), &authorities));
    let file = block_on(bounds.open(Path::new("CLAUDE.md"))).expect("inside the workspace");
    // A clone shares its files, so this replaces the link `fs` holds.
    let _clone = fs.clone().with_link("/w/CLAUDE.md", "/outside/secret.md");
    assert_eq!(block_on(read_all(file.as_ref())).expect("held open"), b"shown\n");
    let reopened = block_on(bounds.open(Path::new("CLAUDE.md")));
    assert!(matches!(reopened, Err(FsError::PermissionDenied(_))));
}

#[test]
fn a_file_that_leads_outside_by_the_time_it_is_opened_is_refused() {
    let by_name = MemoryFileSystem::new().with_file("/w/AGENTS.md", "ok\n");
    let at_open = MemoryFileSystem::new()
        .with_file("/outside/secret.md", "secret\n")
        .with_link("/w/AGENTS.md", "/outside/secret.md");
    let result = lint_opening(&by_name, &at_open);
    assert!(
        matches!(
            result,
            Err(GatherError::Unreadable {
                source: FsError::PermissionDenied(_),
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn the_bytes_linted_are_those_of_the_opened_file() {
    let by_name = MemoryFileSystem::new().with_file("/w/AGENTS.md", "[x](by-name.md)\n");
    let at_open = MemoryFileSystem::new().with_file("/w/AGENTS.md", "[x](opened.md)\n");
    let report = lint_opening(&by_name, &at_open).expect("readable");
    assert_eq!(codes(&report), [("AGENTS.md".to_owned(), Code::BrokenLink)]);
    assert!(report.findings[0].message.contains("opened.md"), "{report:?}");
}

#[test]
fn an_opened_skill_outside_the_workspace_is_read_only_when_authorized() {
    let fs = MemoryFileSystem::new()
        .with_file("/shared/ship/SKILL.md", skill("ship"))
        .with_directory("/w/.agents/skills")
        .with_link("/w/.agents/skills/ship", "/shared/ship");
    let read = |authorities: &SymlinkAuthorities| {
        let bounds = block_on(Bounds::new(&fs, &fs, Path::new("/w"), authorities));
        block_on(bounds.read_to_string(Path::new(".agents/skills/ship/SKILL.md")))
    };
    let authorized = SymlinkAuthorities::from_directories([PathBuf::from("/shared")]);
    assert_eq!(read(&authorized).expect("authorized"), skill("ship"));
    let refused = read(&SymlinkAuthorities::default());
    assert!(matches!(refused, Err(FsError::PermissionDenied(_))), "{refused:?}");
}

#[test]
fn manifests_and_ignore_files_linked_out_of_the_workspace_are_not_read() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "`mise run build` and `cargo test -p a`\n")
        .with_file("/w/vendor/AGENTS.md", "ok\n")
        .with_file("/outside/mise.toml", "[tasks.other]\nrun = \"x\"\n")
        .with_file("/outside/Cargo.toml", "[package]\nname = \"other\"\n")
        .with_file("/outside/ignore", "/vendor/\n")
        .with_link("/w/mise.toml", "/outside/mise.toml")
        .with_link("/w/Cargo.toml", "/outside/Cargo.toml")
        .with_link("/w/.gitignore", "/outside/ignore");
    let report = lint_memory(&fs);
    assert_eq!(codes(&report), []);
    assert_eq!(report.documents.len(), 2);
}

#[test]
fn a_mise_config_that_cannot_be_read_as_text_leaves_the_tasks_unknown() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "`mise run build`\n")
        .with_file("/w/.mise.toml", "[tasks.other]\nrun = \"x\"\n")
        .with_bytes("/w/mise.toml", [0xff, 0xfe]);
    assert_eq!(codes(&lint_memory(&fs)), []);
}

#[test]
fn a_package_manifest_that_cannot_be_read_leaves_its_scripts_unknown() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "`npm run deploy`\n")
        .with_file("/w/package.json", "{\"scripts\": {\"build\": \"x\"}}\n")
        .with_file("/w/app/package.json", "{\"scripts\": {\"deploy\": \"x\"}}\n")
        .with_refused("/w/app/package.json");
    assert_eq!(codes(&lint_memory(&fs)), []);
}
