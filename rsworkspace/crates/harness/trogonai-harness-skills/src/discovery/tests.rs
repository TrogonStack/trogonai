use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::contract::{MAX_FRONTMATTER_BYTES, RootSpec, SkillSource};

const WORKSPACE: [RootSpec<'static>; 2] = [
    RootSpec::new(SkillSource::WorkspaceShared, ".trogonai-agent/skills"),
    RootSpec::new(SkillSource::WorkspaceClaude, ".claude/skills"),
];
const GLOBAL: [RootSpec<'static>; 1] = [RootSpec::new(SkillSource::GlobalAgents, ".agents/skills")];

fn shared_only() -> RootPolicy<'static> {
    RootPolicy {
        workspace_roots: &WORKSPACE[..1],
        managed_root_source: None,
        global_roots: &[],
    }
}

fn skill_file(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\nBody.\n")
}

fn discover(files: &MemoryFileSystem, policy: &RootPolicy<'_>) -> SkillDiscovery {
    block_on(load_visible_skills(
        SkillHost::new(files, Some(files)),
        Some(Path::new("/work")),
        Some(Path::new("/home/dev")),
        Path::new("/opt/trogonai/skills"),
        policy,
    ))
}

fn names(discovery: &SkillDiscovery) -> Vec<&str> {
    discovery.skills.iter().map(|skill| skill.name().as_str()).collect()
}

#[test]
fn a_workspace_that_defines_no_skills_is_not_a_problem() {
    let files = MemoryFileSystem::new();

    let discovery = discover(&files, &shared_only());

    assert_eq!(discovery, SkillDiscovery::default());
}

#[test]
fn every_skill_in_a_root_is_found_in_the_order_a_person_would_read_them() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/work/.trogonai-agent/skills/review/SKILL.md",
            skill_file("review", "b"),
        )
        .with_file("/work/.trogonai-agent/skills/audit/SKILL.md", skill_file("audit", "a"));

    let discovery = discover(&files, &shared_only());

    assert_eq!(names(&discovery), ["audit", "review"]);
    assert_eq!(discovery.skills[0].description(), "a");
    assert!(discovery.diagnostics.is_empty());
}

#[test]
fn a_skill_that_says_nothing_about_itself_is_named_after_its_directory() {
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/review/SKILL.md", "Just a body.\n");

    let discovery = discover(&files, &shared_only());

    assert_eq!(names(&discovery), ["review"]);
    assert_eq!(discovery.skills[0].description(), "");
}

#[test]
fn a_skill_is_recorded_where_it_was_listed_and_where_it_may_read_from() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/review/SKILL.md",
        skill_file("review", "a"),
    );

    let discovery = discover(&files, &shared_only());

    let skill = &discovery.skills[0];
    assert_eq!(skill.path(), Path::new("/work/.trogonai-agent/skills/review"));
    assert_eq!(skill.read_authority(), Some(Path::new("/work")));
    assert_eq!(skill.source(), SkillSource::WorkspaceShared);
}

#[test]
fn a_directory_holding_no_skill_file_is_passed_over_in_silence() {
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/notes/README.md", "nothing here\n");

    let discovery = discover(&files, &shared_only());

    assert_eq!(discovery, SkillDiscovery::default());
}

#[test]
fn a_root_with_a_file_in_its_place_is_reported_rather_than_ignored() {
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills", "not a directory\n");

    let discovery = discover(&files, &shared_only());

    assert!(discovery.skills.is_empty());
    assert_eq!(
        discovery.diagnostics,
        [SkillDiagnostic::new(
            "/work/.trogonai-agent/skills",
            SkillSource::WorkspaceShared,
            SkillDiagnosticScope::Root,
            SkillDiagnosticCause::Unreadable,
        )]
    );
}

#[test]
fn a_root_nobody_may_read_is_reported_rather_than_read_as_empty() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/work/.trogonai-agent/skills/review/SKILL.md",
            skill_file("review", "a"),
        )
        .with_refused("/work/.trogonai-agent/skills");

    let discovery = discover(&files, &shared_only());

    assert!(discovery.skills.is_empty());
    assert_eq!(discovery.diagnostics.len(), 1);
    assert_eq!(discovery.diagnostics[0].scope, SkillDiagnosticScope::Root);
}

#[test]
fn a_skill_file_that_is_not_a_file_is_reported_against_its_candidate() {
    let files =
        MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/review/SKILL.md/inner.txt", "surprise\n");

    let discovery = discover(&files, &shared_only());

    assert!(discovery.skills.is_empty());
    assert_eq!(
        discovery.diagnostics,
        [SkillDiagnostic::new(
            "/work/.trogonai-agent/skills/review",
            SkillSource::WorkspaceShared,
            SkillDiagnosticScope::Candidate,
            SkillDiagnosticCause::Unreadable,
        )]
    );
}

#[test]
fn frontmatter_that_never_closes_is_reported_as_what_is_wrong_with_it() {
    let files =
        MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/review/SKILL.md", "---\nname: review\n");

    let discovery = discover(&files, &shared_only());

    assert!(discovery.skills.is_empty());
    assert_eq!(
        discovery.diagnostics[0].cause,
        SkillDiagnosticCause::InvalidMetadata(InvalidMetadataCause::MissingClosingDelimiter),
    );
}

#[test]
fn frontmatter_longer_than_anyone_will_read_is_refused_before_it_is_read() {
    let mut content = String::from("---\nname: review\ndescription: ");
    content.push_str(&"a".repeat(MAX_FRONTMATTER_BYTES + 16));
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/review/SKILL.md", content);

    let discovery = discover(&files, &shared_only());

    assert!(discovery.skills.is_empty());
    assert_eq!(discovery.diagnostics[0].cause, SkillDiagnosticCause::Oversized);
}

#[test]
fn a_link_inside_the_workspace_is_followed() {
    let files = MemoryFileSystem::new()
        .with_file("/work/vendor/review/SKILL.md", skill_file("review", "a"))
        .with_link("/work/.trogonai-agent/skills/review", "/work/vendor/review");

    let discovery = discover(&files, &shared_only());

    assert_eq!(names(&discovery), ["review"]);
    assert_eq!(
        discovery.skills[0].path(),
        Path::new("/work/.trogonai-agent/skills/review")
    );
}

#[test]
fn a_linked_candidate_outside_the_workspace_is_found_when_an_external_authority_allows_it() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/external-store/linked-skill/SKILL.md",
            skill_file("linked-skill", "external link"),
        )
        .with_link("/work/.codex/skills/linked-skill", "/external-store/linked-skill")
        .with_directory("/work/.trogonai-agent/skills");
    let authorities = SymlinkAuthorities::from_directories([PathBuf::from("/external-store")]);

    let discovery = block_on(load_visible_skills_with_authorities(
        SkillHost::new(&files, Some(&files)),
        Some(Path::new("/work")),
        Some(Path::new("/home")),
        Path::new("/work/.trogonai-agent/skills"),
        &RootPolicy {
            workspace_roots: &[RootSpec::new(SkillSource::WorkspaceCodex, ".codex/skills")],
            managed_root_source: None,
            global_roots: &[],
        },
        &authorities,
    ));

    assert_eq!(names(&discovery), ["linked-skill"]);
    assert!(discovery.diagnostics.is_empty());

    let opening = block_on(open_validated_skill_candidate_with_authorities(
        SkillHost::new(&files, Some(&files)),
        &discovery.skills[0],
        &authorities,
    ));
    assert_eq!(
        opening,
        SkillCandidateOpening::Current {
            directory: SkillDirectory::resolved(PathBuf::from("/external-store/linked-skill")),
            name: SkillName::new("linked-skill").expect("test names are valid"),
            description: String::from("external link"),
        }
    );
}

#[test]
fn a_profile_stated_directory_admits_a_linked_skill_and_an_empty_list_takes_it_back() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/Volumes/store/configured-skill/SKILL.md",
            skill_file("configured-skill", "configured external link"),
        )
        .with_link("/external-store", "/Volumes/store")
        .with_link(
            "/work/.codex/skills/configured-skill",
            "/external-store/configured-skill",
        )
        .with_file("/Volumes/store/not-a-skill-directory", "plain file")
        .with_link("/work/.codex/skills/flat", "/external-store/not-a-skill-directory")
        .with_directory("/work/.trogonai-agent/skills");
    let policy = RootPolicy {
        workspace_roots: &[RootSpec::new(SkillSource::WorkspaceCodex, ".codex/skills")],
        managed_root_source: None,
        global_roots: &[],
    };
    let resolved = |stated: serde_json::Value| {
        let stated = trogonai_harness_config::SkillSymlinkAuthorities::parse(&stated).expect("absolute directories");
        block_on(SymlinkAuthorities::resolve(
            &files,
            Some(&stated),
            &trogonai_harness_host::MapEnvironment::new(),
        ))
    };
    let discover_with = |authorities: &SymlinkAuthorities| {
        block_on(load_visible_skills_with_authorities(
            SkillHost::new(&files, Some(&files)),
            Some(Path::new("/work")),
            Some(Path::new("/home")),
            Path::new("/work/.trogonai-agent/skills"),
            &policy,
            authorities,
        ))
    };
    let unavailable = |name: &str| {
        SkillDiagnostic::new(
            format!("/work/.codex/skills/{name}"),
            SkillSource::WorkspaceCodex,
            SkillDiagnosticScope::Candidate,
            SkillDiagnosticCause::LinkedCandidateUnavailable,
        )
    };

    let admitted = resolved(serde_json::json!(["/external-store"]));
    let discovery = discover_with(&admitted);
    assert_eq!(names(&discovery), ["configured-skill"]);
    assert_eq!(discovery.diagnostics, [unavailable("flat")]);
    assert_eq!(
        block_on(open_validated_skill_candidate_with_authorities(
            SkillHost::new(&files, Some(&files)),
            &discovery.skills[0],
            &admitted,
        )),
        SkillCandidateOpening::Current {
            directory: SkillDirectory::resolved(PathBuf::from("/Volumes/store/configured-skill")),
            name: SkillName::new("configured-skill").expect("test names are valid"),
            description: String::from("configured external link"),
        }
    );

    let withdrawn = resolved(serde_json::json!([]));
    let discovery = discover_with(&withdrawn);
    assert!(discovery.skills.is_empty());
    assert_eq!(
        discovery.diagnostics,
        [unavailable("configured-skill"), unavailable("flat")]
    );
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
#[test]
fn on_disk_a_stated_directory_admits_only_a_linked_regular_skill_file() {
    let scratch = std::env::temp_dir().join(format!(
        "trogonai-skills-authority-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is past the epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&scratch).expect("a scratch directory");
    // Production workspaces come from getcwd, which is already physical;
    // a temp dir under a linked ancestor (macOS /var) is not.
    let scratch = scratch.canonicalize().expect("the scratch directory exists");
    let store = scratch.join("store");
    let elsewhere = scratch.join("elsewhere");
    let skills = scratch.join("work/.codex/skills");
    for directory in [
        store.join("linked"),
        store.join("piped"),
        elsewhere.join("stray"),
        skills.clone(),
        scratch.join("work/.trogonai-agent/skills"),
    ] {
        std::fs::create_dir_all(directory).expect("scratch directories");
    }
    std::fs::write(store.join("linked/SKILL.md"), skill_file("linked", "a regular file")).expect("a skill file");
    nix::unistd::mkfifo(
        &store.join("piped/SKILL.md"),
        nix::sys::stat::Mode::from_bits_truncate(0o600),
    )
    .expect("a named pipe");
    std::fs::write(elsewhere.join("stray/SKILL.md"), skill_file("stray", "unstated")).expect("a skill file");
    for name in ["linked", "piped"] {
        std::os::unix::fs::symlink(store.join(name), skills.join(name)).expect("a link");
    }
    std::os::unix::fs::symlink(elsewhere.join("stray"), skills.join("stray")).expect("a link");

    let files = trogonai_harness_host_native::fs::NativeFileSystem::new();
    let stated = trogonai_harness_config::SkillSymlinkAuthorities::parse(&serde_json::json!([store
        .to_str()
        .expect("a text path")]))
    .expect("an absolute directory");
    let authorities = block_on(SymlinkAuthorities::resolve(
        &files,
        Some(&stated),
        &trogonai_harness_host::MapEnvironment::new(),
    ));
    let policy = RootPolicy {
        workspace_roots: &[RootSpec::new(SkillSource::WorkspaceCodex, ".codex/skills")],
        managed_root_source: None,
        global_roots: &[],
    };
    let discovery = block_on(load_visible_skills_with_authorities(
        SkillHost::new(&files, Some(&trogonai_harness_host_native::NativeDirectoryTree::new())),
        Some(&scratch.join("work")),
        None,
        &scratch.join("work/.trogonai-agent/skills"),
        &policy,
        &authorities,
    ));
    let refused = |name: &str| {
        discovery
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.path == skills.join(name))
            .map(|diagnostic| diagnostic.cause)
    };

    assert_eq!(names(&discovery), ["linked"]);
    assert_eq!(refused("piped"), Some(SkillDiagnosticCause::Unreadable));
    assert_eq!(refused("stray"), Some(SkillDiagnosticCause::LinkedCandidateUnavailable));

    std::fs::remove_dir_all(&scratch).expect("scratch cleanup");
}

#[test]
fn a_link_leading_out_of_the_workspace_is_refused_and_said_so() {
    let files = MemoryFileSystem::new()
        .with_file("/elsewhere/review/SKILL.md", skill_file("review", "a"))
        .with_link("/work/.trogonai-agent/skills/review", "/elsewhere/review");

    let discovery = discover(&files, &shared_only());

    assert!(discovery.skills.is_empty());
    assert_eq!(
        discovery.diagnostics,
        [SkillDiagnostic::new(
            "/work/.trogonai-agent/skills/review",
            SkillSource::WorkspaceShared,
            SkillDiagnosticScope::Candidate,
            SkillDiagnosticCause::LinkedCandidateUnavailable,
        )]
    );
}

#[test]
fn a_linked_candidate_that_points_nowhere_is_diagnosed_as_unavailable() {
    let files = MemoryFileSystem::new()
        .with_link("/work/.codex/skills/missing-skill", "../../skill-source/missing-skill")
        .with_directory("/work/.trogonai-agent/skills");

    let discovery = block_on(load_visible_skills(
        SkillHost::new(&files, Some(&files)),
        Some(Path::new("/work")),
        Some(Path::new("/home/dev")),
        Path::new("/work/.trogonai-agent/skills"),
        &RootPolicy {
            workspace_roots: &[RootSpec::new(SkillSource::WorkspaceCodex, ".codex/skills")],
            managed_root_source: None,
            global_roots: &[],
        },
    ));

    assert!(discovery.skills.is_empty());
    assert_eq!(discovery.diagnostics.len(), 1);
    assert_eq!(
        discovery.diagnostics[0].path,
        Path::new("/work/.codex/skills/missing-skill")
    );
    assert_eq!(
        discovery.diagnostics[0].cause,
        SkillDiagnosticCause::LinkedCandidateUnavailable
    );
}

#[test]
fn canonical_candidates_deduplicate_aliases_without_collapsing_same_name_skills() {
    let files = MemoryFileSystem::new()
        .with_file("/work/shared/alpha/SKILL.md", skill_file("review", "alpha workflow"))
        .with_file(
            "/work/.claude/skills/beta/SKILL.md",
            skill_file("review", "beta workflow"),
        )
        .with_link("/work/.claude/skills/linked", "/work/shared/alpha")
        .with_link("/work/.agents/skills/linked", "/work/shared/alpha");

    let workspace_roots = [
        RootSpec::new(SkillSource::WorkspaceClaude, ".claude/skills"),
        RootSpec::new(SkillSource::WorkspaceAgents, ".agents/skills"),
    ];
    let discovery = block_on(load_visible_skills(
        SkillHost::new(&files, Some(&files)),
        Some(Path::new("/work")),
        None,
        Path::new("/opt/trogonai/skills"),
        &RootPolicy {
            workspace_roots: &workspace_roots,
            managed_root_source: None,
            global_roots: &[],
        },
    ));

    assert_eq!(discovery.skills.len(), 2);
    assert_eq!(discovery.skills[0].description(), "beta workflow");
    assert_eq!(discovery.skills[0].source(), SkillSource::WorkspaceClaude);
    assert_eq!(discovery.skills[1].description(), "alpha workflow");
    assert_eq!(discovery.skills[1].source(), SkillSource::WorkspaceClaude);
    assert_eq!(discovery.skills[1].path(), Path::new("/work/.claude/skills/linked"));
    assert!(discovery.diagnostics.is_empty());
}

#[test]
fn a_link_where_no_link_may_be_followed_is_never_even_considered() {
    let files = MemoryFileSystem::new()
        .with_file("/opt/other/review/SKILL.md", skill_file("review", "a"))
        .with_link("/opt/trogonai/skills/review", "/opt/other/review")
        .with_file("/opt/trogonai/skills/audit/SKILL.md", skill_file("audit", "b"));

    let discovery = discover(
        &files,
        &RootPolicy {
            workspace_roots: &[],
            managed_root_source: Some(SkillSource::GlobalTrogonai),
            global_roots: &[],
        },
    );

    assert_eq!(names(&discovery), ["audit"]);
    assert!(discovery.diagnostics.is_empty());
}

#[test]
fn a_root_that_is_a_link_is_refused_where_no_ancestor_allows_one() {
    let files = MemoryFileSystem::new()
        .with_file("/opt/other/review/SKILL.md", skill_file("review", "a"))
        .with_link("/opt/trogonai/skills", "/opt/other");

    let discovery = discover(
        &files,
        &RootPolicy {
            workspace_roots: &[],
            managed_root_source: Some(SkillSource::GlobalTrogonai),
            global_roots: &[],
        },
    );

    assert!(discovery.skills.is_empty());
    assert_eq!(
        discovery.diagnostics,
        [SkillDiagnostic::new(
            "/opt/trogonai/skills",
            SkillSource::GlobalTrogonai,
            SkillDiagnosticScope::Root,
            SkillDiagnosticCause::Unreadable,
        )]
    );
}

#[test]
fn every_root_contributes_in_the_order_it_was_named() {
    let files = MemoryFileSystem::new()
        .with_file("/work/.trogonai-agent/skills/one/SKILL.md", skill_file("one", "a"))
        .with_file("/work/.claude/skills/two/SKILL.md", skill_file("two", "b"))
        .with_file("/opt/trogonai/skills/three/SKILL.md", skill_file("three", "c"))
        .with_file("/home/dev/.agents/skills/four/SKILL.md", skill_file("four", "d"));

    let discovery = discover(
        &files,
        &RootPolicy {
            workspace_roots: &WORKSPACE,
            managed_root_source: Some(SkillSource::GlobalTrogonai),
            global_roots: &GLOBAL,
        },
    );

    assert_eq!(names(&discovery), ["one", "two", "three", "four"]);
    assert!(discovery.diagnostics.is_empty());
}

fn discover_beside_home(files: &MemoryFileSystem) -> SkillDiscovery {
    block_on(load_visible_skills(
        SkillHost::new(files, Some(files)),
        Some(Path::new("/vol/repo/app")),
        Some(Path::new("/home/dev")),
        Path::new("/opt/trogonai/skills"),
        &shared_only(),
    ))
}

#[test]
fn a_home_beside_the_workspace_stops_the_walk_at_the_enclosing_repo_and_nothing_above_it_is_read() {
    let files = MemoryFileSystem::new()
        .with_file("/vol/repo/.git", "gitdir: /elsewhere\n")
        .with_file(
            "/vol/repo/app/.trogonai-agent/skills/near/SKILL.md",
            skill_file("near", "a"),
        )
        .with_file(
            "/vol/repo/.trogonai-agent/skills/project/SKILL.md",
            skill_file("project", "b"),
        )
        .with_file(
            "/vol/.trogonai-agent/skills/outside/SKILL.md",
            skill_file("outside", "c"),
        );

    let discovery = discover_beside_home(&files);

    assert_eq!(names(&discovery), ["near", "project"]);
    assert!(discovery.diagnostics.is_empty());
}

#[test]
fn a_home_beside_the_workspace_with_no_repo_reads_only_the_workspace_root() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/vol/repo/app/.trogonai-agent/skills/near/SKILL.md",
            skill_file("near", "a"),
        )
        .with_file(
            "/vol/repo/.trogonai-agent/skills/above/SKILL.md",
            skill_file("above", "b"),
        );

    let discovery = discover_beside_home(&files);

    assert_eq!(names(&discovery), ["near"]);
    assert!(discovery.diagnostics.is_empty());
}

#[test]
fn one_unreadable_candidate_does_not_cost_the_rest_of_its_root() {
    let files = MemoryFileSystem::new()
        .with_file("/work/.trogonai-agent/skills/audit/SKILL.md", skill_file("audit", "a"))
        .with_file("/work/.trogonai-agent/skills/broken/SKILL.md", "---\nname: broken\n")
        .with_file(
            "/work/.trogonai-agent/skills/review/SKILL.md",
            skill_file("review", "c"),
        );

    let discovery = discover(&files, &shared_only());

    assert_eq!(names(&discovery), ["audit", "review"]);
    assert_eq!(discovery.diagnostics.len(), 1);
    assert_eq!(
        discovery.diagnostics[0].path,
        Path::new("/work/.trogonai-agent/skills/broken")
    );
}

fn advertised(files: &MemoryFileSystem, skill: &Skill) -> SkillCandidateOpening {
    block_on(open_validated_skill_candidate(
        SkillHost::new(files, Some(files)),
        skill,
    ))
}

fn catalog_entry(path: &str, name: &str, authority: Option<&str>) -> Skill {
    let skill = Skill::new(
        SkillName::new(name).expect("test names are valid"),
        String::from("a"),
        PathBuf::from(path),
        SkillSource::WorkspaceShared,
    );
    match authority {
        Some(authority) => skill.with_read_authority(PathBuf::from(authority)),
        None => skill,
    }
}

#[test]
fn a_skill_still_where_the_catalog_left_it_is_read_again_rather_than_trusted() {
    let files = MemoryFileSystem::new().with_file(
        "/opt/trogonai/skills/review/SKILL.md",
        skill_file("review", "what it says now"),
    );

    let opening = advertised(&files, &catalog_entry("/opt/trogonai/skills/review", "review", None));

    assert_eq!(
        opening,
        SkillCandidateOpening::Current {
            directory: SkillDirectory::resolved(PathBuf::from("/opt/trogonai/skills/review")),
            name: SkillName::new("review").expect("test names are valid"),
            description: String::from("what it says now"),
        }
    );
}

#[test]
fn a_skill_that_has_been_removed_is_said_to_be_gone_rather_than_broken() {
    let files = MemoryFileSystem::new().with_directory("/opt/trogonai/skills");

    let opening = advertised(&files, &catalog_entry("/opt/trogonai/skills/review", "review", None));

    assert_eq!(opening, SkillCandidateOpening::Missing);
}

#[test]
fn a_skill_directory_that_lost_its_metadata_file_is_gone_too() {
    let files = MemoryFileSystem::new().with_file("/opt/trogonai/skills/review/notes.md", "still here\n");

    let opening = advertised(&files, &catalog_entry("/opt/trogonai/skills/review", "review", None));

    assert_eq!(opening, SkillCandidateOpening::Missing);
}

#[test]
fn a_directory_that_now_holds_a_different_skill_is_not_the_one_that_was_picked() {
    let files = MemoryFileSystem::new().with_file("/opt/trogonai/skills/review/SKILL.md", skill_file("audit", "a"));

    let opening = advertised(&files, &catalog_entry("/opt/trogonai/skills/review", "review", None));

    assert_eq!(opening, SkillCandidateOpening::NameMismatch);
}

#[test]
fn a_skill_whose_metadata_stopped_parsing_says_why_it_cannot_be_used() {
    let files = MemoryFileSystem::new().with_file("/opt/trogonai/skills/review/SKILL.md", "---\nname: review\n");

    let opening = advertised(&files, &catalog_entry("/opt/trogonai/skills/review", "review", None));

    assert_eq!(
        opening,
        SkillCandidateOpening::Skipped(SkillDiagnosticCause::InvalidMetadata(
            InvalidMetadataCause::MissingClosingDelimiter
        ))
    );
}

#[test]
fn a_link_put_in_place_of_a_strict_skill_is_refused_rather_than_followed() {
    let files = MemoryFileSystem::new()
        .with_file("/opt/other/review/SKILL.md", skill_file("review", "a"))
        .with_link("/opt/trogonai/skills/review", "/opt/other/review");

    let opening = advertised(&files, &catalog_entry("/opt/trogonai/skills/review", "review", None));

    assert_eq!(
        opening,
        SkillCandidateOpening::Skipped(SkillDiagnosticCause::Unreadable)
    );
}

#[test]
fn a_link_put_above_a_strict_skill_is_refused_too() {
    let files = MemoryFileSystem::new()
        .with_file("/opt/real/review/SKILL.md", skill_file("review", "a"))
        .with_link("/opt/trogonai/skills", "/opt/real");

    let opening = advertised(&files, &catalog_entry("/opt/trogonai/skills/review", "review", None));

    assert_eq!(
        opening,
        SkillCandidateOpening::Skipped(SkillDiagnosticCause::Unreadable)
    );
}

#[test]
fn a_link_a_workspace_allows_is_followed_when_the_skill_is_read_again() {
    let files = MemoryFileSystem::new()
        .with_file("/work/vendor/review/SKILL.md", skill_file("review", "a"))
        .with_link("/work/.trogonai-agent/skills/review", "/work/vendor/review");

    let opening = advertised(
        &files,
        &catalog_entry("/work/.trogonai-agent/skills/review", "review", Some("/work")),
    );

    assert_eq!(
        opening,
        SkillCandidateOpening::Current {
            directory: SkillDirectory::resolved(PathBuf::from("/work/vendor/review")),
            name: SkillName::new("review").expect("test names are valid"),
            description: String::from("a"),
        }
    );
}

#[test]
fn a_link_that_now_leads_out_of_the_workspace_is_refused() {
    let files = MemoryFileSystem::new()
        .with_file("/elsewhere/review/SKILL.md", skill_file("review", "a"))
        .with_link("/work/.trogonai-agent/skills/review", "/elsewhere/review");

    let opening = advertised(
        &files,
        &catalog_entry("/work/.trogonai-agent/skills/review", "review", Some("/work")),
    );

    assert_eq!(
        opening,
        SkillCandidateOpening::Skipped(SkillDiagnosticCause::Unreadable)
    );
}
