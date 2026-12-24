use std::path::{Path, PathBuf};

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

fn discover(files: &MemoryFileSystem, request: &InstructionDiscovery<'_>) -> Vec<DiscoveredInstruction> {
    block_on(discover_instructions(files, request)).expect("granted files read")
}

#[test]
fn workspace_root_discovery_matches_the_current_loader_when_trust_is_unavailable() {
    let files = MemoryFileSystem::new()
        .with_file("/w/AGENTS.md", "agents guidance\n")
        .with_file("/w/CLAUDE.md", "claude guidance\n")
        .with_file("/w/src/AGENTS.md", "nested guidance\n");
    let names = ["AGENTS.md", "CLAUDE.md"];
    let current = load(&files);
    let found = discover(&files, &InstructionDiscovery::workspace_root(Path::new("/w"), &names));

    assert_eq!(current, Some(Instructions::new("AGENTS.md", "agents guidance\n")));
    assert_eq!(paths_of(&found), [Path::new("/w/AGENTS.md")]);
    assert_eq!(
        found[0].as_instructions(),
        current.expect("current loader found a file")
    );
    assert!(!InstructionGrant::only("/w").roots().is_empty());
}

fn paths_of(found: &[DiscoveredInstruction]) -> Vec<&Path> {
    found.iter().map(DiscoveredInstruction::path).collect()
}

#[test]
fn user_guidance_is_loaded_when_the_host_granted_that_file() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/.freehand/AGENTS.md", "user rule\n")
        .with_file("/repo/AGENTS.md", "project rule\n");
    let user = Path::new("/home/dev/.freehand/AGENTS.md");
    let workspace = Path::new("/repo");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(workspace),
        project_root: Some(workspace),
        user_file: Some(user),
        agent_dir: None,
        grant: InstructionGrant::of([workspace.to_path_buf(), user.to_path_buf()]),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::WorkspaceRoot,
        project_names: &["AGENTS.md", "CLAUDE.md"],
        strip_bom: false,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(
        paths_of(&found),
        [Path::new("/home/dev/.freehand/AGENTS.md"), Path::new("/repo/AGENTS.md")]
    );
    assert_eq!(found[0].origin(), InstructionOrigin::User);
    assert_eq!(found[0].content(), "user rule\n");
    assert_eq!(found[1].origin(), InstructionOrigin::Project);
    assert_eq!(found[1].content(), "project rule\n");
}

#[test]
fn a_named_user_file_outside_the_grant_is_not_read() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/.freehand/AGENTS.md", "user rule\n")
        .with_refused("/home/dev/.freehand/AGENTS.md")
        .with_file("/repo/AGENTS.md", "project rule\n");
    let user = Path::new("/home/dev/.freehand/AGENTS.md");
    let workspace = Path::new("/repo");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(workspace),
        project_root: Some(workspace),
        user_file: Some(user),
        agent_dir: None,
        grant: InstructionGrant::only(workspace),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::WorkspaceRoot,
        project_names: &["AGENTS.md", "CLAUDE.md"],
        strip_bom: false,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(paths_of(&found), [Path::new("/repo/AGENTS.md")]);
    assert_eq!(found[0].content(), "project rule\n");
}

#[test]
fn a_trusted_nested_repo_reads_one_file_from_the_project_root_down_to_cwd() {
    let files = MemoryFileSystem::new()
        .with_file("/repo/AGENTS.md", "root rule\n")
        .with_file("/repo/crates/CLAUDE.md", "crate rule\n")
        .with_file("/repo/crates/parser/AGENTS.md", "parser rule\n")
        .with_file("/repo/crates/parser/CLAUDE.md", "ignored sibling\n")
        .with_file("/outside/AGENTS.md", "outside\n");
    let workspace = Path::new("/repo");
    let cwd = Path::new("/repo/crates/parser");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(cwd),
        project_root: Some(workspace),
        user_file: None,
        agent_dir: None,
        grant: InstructionGrant::only(workspace),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::ProjectRootToCwd,
        project_names: &["AGENTS.md", "CLAUDE.md"],
        strip_bom: false,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(
        paths_of(&found),
        [
            Path::new("/repo/AGENTS.md"),
            Path::new("/repo/crates/CLAUDE.md"),
            Path::new("/repo/crates/parser/AGENTS.md"),
        ]
    );
    assert_eq!(
        found.iter().map(DiscoveredInstruction::content).collect::<Vec<_>>(),
        ["root rule\n", "crate rule\n", "parser rule\n"]
    );
}

#[test]
fn an_untrusted_root_drops_project_files_and_keeps_granted_user_guidance() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/.freehand/AGENTS.md", "user rule\n")
        .with_file("/repo/AGENTS.md", "project rule\n")
        .with_file("/repo/src/AGENTS.md", "nested rule\n");
    let user = Path::new("/home/dev/.freehand/AGENTS.md");
    let workspace = Path::new("/repo");
    let cwd = Path::new("/repo/src");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(cwd),
        project_root: Some(workspace),
        user_file: Some(user),
        agent_dir: None,
        grant: InstructionGrant::of([workspace.to_path_buf(), user.to_path_buf()]),
        trust: InstructionTrust::Untrusted,
        walk: InstructionWalk::ProjectRootToCwd,
        project_names: &["AGENTS.md", "CLAUDE.md"],
        strip_bom: false,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(paths_of(&found), [Path::new("/home/dev/.freehand/AGENTS.md")]);
    assert_eq!(found[0].origin(), InstructionOrigin::User);
}

#[test]
fn unavailable_trust_keeps_the_workspace_root_load_even_when_a_walk_was_asked() {
    let files = MemoryFileSystem::new()
        .with_file("/repo/AGENTS.md", "root rule\n")
        .with_file("/repo/src/AGENTS.md", "nested rule\n")
        .with_file("/home/dev/.pi/agent/AGENTS.md", "agent rule\n");
    let workspace = Path::new("/repo");
    let cwd = Path::new("/repo/src");
    let agent = Path::new("/home/dev/.pi/agent");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(cwd),
        project_root: Some(workspace),
        user_file: None,
        agent_dir: Some(agent),
        grant: InstructionGrant::of([workspace.to_path_buf(), agent.to_path_buf()]),
        trust: InstructionTrust::Unavailable,
        walk: InstructionWalk::AncestorsFromCwd,
        project_names: &["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"],
        strip_bom: true,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(paths_of(&found), [Path::new("/repo/AGENTS.md")]);
    assert_eq!(found[0].content(), "root rule\n");
}

#[test]
fn trusted_ancestor_walk_loads_the_agent_dir_then_ancestors_root_first() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/.pi/agent/AGENTS.md", "agent rule\n")
        .with_file("/AGENTS.md", "filesystem root\n")
        .with_file("/repo/AGENTS.md", "repo rule\n")
        .with_file("/repo/src/CLAUDE.md", "src rule\n")
        .with_refused("/AGENTS.md");
    let workspace = Path::new("/repo");
    let cwd = Path::new("/repo/src");
    let agent = Path::new("/home/dev/.pi/agent");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(cwd),
        project_root: Some(workspace),
        user_file: None,
        agent_dir: Some(agent),
        grant: InstructionGrant::of([workspace.to_path_buf(), agent.to_path_buf()]),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::AncestorsFromCwd,
        project_names: &["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"],
        strip_bom: true,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(
        paths_of(&found),
        [
            Path::new("/home/dev/.pi/agent/AGENTS.md"),
            Path::new("/repo/AGENTS.md"),
            Path::new("/repo/src/CLAUDE.md"),
        ]
    );
    assert_eq!(found[0].origin(), InstructionOrigin::Agent);
    assert_eq!(found[1].origin(), InstructionOrigin::Project);
}

#[test]
fn an_override_file_wins_over_later_candidate_names_in_the_same_directory() {
    let files = MemoryFileSystem::new()
        .with_file("/repo/AGENTS.override.md", "override rule\n")
        .with_file("/repo/AGENTS.md", "agents rule\n")
        .with_file("/repo/CLAUDE.md", "claude rule\n");
    let workspace = Path::new("/repo");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(workspace),
        project_root: Some(workspace),
        user_file: None,
        agent_dir: None,
        grant: InstructionGrant::only(workspace),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::AncestorsFromCwd,
        project_names: &["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"],
        strip_bom: true,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(paths_of(&found), [Path::new("/repo/AGENTS.override.md")]);
    assert_eq!(found[0].file_name(), "AGENTS.override.md");
    assert_eq!(found[0].content(), "override rule\n");
}

#[test]
fn a_nested_worktree_shadows_the_matching_main_checkout_guidance() {
    let files = MemoryFileSystem::new()
        .with_file("/repo/.git-worktree/AGENTS.md", "worktree copy\n")
        .with_file("/repo/AGENTS.md", "main copy\n");
    let worktree = Path::new("/repo/.git-worktree");
    let request = InstructionDiscovery {
        workspace: worktree,
        cwd: Some(worktree),
        project_root: Some(worktree),
        user_file: None,
        agent_dir: None,
        grant: InstructionGrant::only("/repo"),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::AncestorsFromCwd,
        project_names: &["AGENTS.md", "CLAUDE.md"],
        strip_bom: false,
        shadows: &[(
            PathBuf::from("/repo/.git-worktree/AGENTS.md"),
            PathBuf::from("/repo/AGENTS.md"),
        )],
    };

    let found = discover(&files, &request);

    assert_eq!(paths_of(&found), [Path::new("/repo/.git-worktree/AGENTS.md")]);
    assert_eq!(found[0].content(), "worktree copy\n");
}

#[test]
fn a_leading_bom_is_removed_when_the_request_asks_for_it() {
    let files = MemoryFileSystem::new().with_file("/repo/AGENTS.md", "\u{feff}agents guidance\n");
    let workspace = Path::new("/repo");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(workspace),
        project_root: None,
        user_file: None,
        agent_dir: None,
        grant: InstructionGrant::only(workspace),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::WorkspaceRoot,
        project_names: &["AGENTS.md"],
        strip_bom: true,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(found[0].content(), "agents guidance\n");
}

#[test]
fn discovered_guidance_is_prepended_once_in_discovery_order() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/.freehand/AGENTS.md", "user rule\n")
        .with_file("/repo/AGENTS.md", "project rule\n");
    let user = Path::new("/home/dev/.freehand/AGENTS.md");
    let workspace = Path::new("/repo");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(workspace),
        project_root: Some(workspace),
        user_file: Some(user),
        agent_dir: None,
        grant: InstructionGrant::of([workspace.to_path_buf(), user.to_path_buf()]),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::WorkspaceRoot,
        project_names: &["AGENTS.md", "CLAUDE.md"],
        strip_bom: false,
        shadows: &[],
    };
    let found = discover(&files, &request);

    assert_eq!(
        prepend_discovered(&found, "Fix the bug."),
        "<instructions source=\"AGENTS.md\">\nuser rule\n</instructions>\n\n<instructions source=\"AGENTS.md\">\nproject rule\n</instructions>\n\nFix the bug."
    );
}

#[test]
fn discovered_guidance_joins_the_system_prompt_in_discovery_order() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/.pi/agent/AGENTS.md", "agent rule\n")
        .with_file("/repo/CLAUDE.md", "project rule\n");
    let workspace = Path::new("/repo");
    let agent = Path::new("/home/dev/.pi/agent");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(workspace),
        project_root: Some(workspace),
        user_file: None,
        agent_dir: Some(agent),
        grant: InstructionGrant::of([workspace.to_path_buf(), agent.to_path_buf()]),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::AncestorsFromCwd,
        project_names: &["AGENTS.md", "CLAUDE.md"],
        strip_bom: false,
        shadows: &[],
    };
    let found = discover(&files, &request);

    assert_eq!(
        append_discovered_to_system_prompt(&found, "You are an agent.\n"),
        "You are an agent.\n\n# Project context\n\nFrom AGENTS.md:\n\nagent rule\n\n# Project context\n\nFrom CLAUDE.md:\n\nproject rule"
    );
}

#[test]
fn a_guidance_link_that_lands_outside_the_grant_is_not_used() {
    let files = MemoryFileSystem::new()
        .with_file("/secret/AGENTS.md", "secret rule\n")
        .with_link("/repo/AGENTS.md", "/secret/AGENTS.md")
        .with_file("/repo/CLAUDE.md", "project rule\n");
    let workspace = Path::new("/repo");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(workspace),
        project_root: Some(workspace),
        user_file: None,
        agent_dir: None,
        grant: InstructionGrant::only(workspace),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::WorkspaceRoot,
        project_names: &["AGENTS.md", "CLAUDE.md"],
        strip_bom: false,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(paths_of(&found), [Path::new("/repo/CLAUDE.md")]);
    assert_eq!(found[0].content(), "project rule\n");
}

#[test]
fn uppercase_agents_is_read_when_earlier_override_names_are_missing() {
    let files = MemoryFileSystem::new().with_file("/repo/AGENTS.MD", "uppercase rule\n");
    let workspace = Path::new("/repo");
    let request = InstructionDiscovery {
        workspace,
        cwd: Some(workspace),
        project_root: Some(workspace),
        user_file: None,
        agent_dir: None,
        grant: InstructionGrant::only(workspace),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::AncestorsFromCwd,
        project_names: &["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"],
        strip_bom: true,
        shadows: &[],
    };

    let found = discover(&files, &request);

    assert_eq!(paths_of(&found), [Path::new("/repo/AGENTS.MD")]);
    assert_eq!(found[0].content(), "uppercase rule\n");
}

#[test]
fn workspace_only_discovery_refuses_an_external_link_without_a_trust_decision() {
    let files = MemoryFileSystem::new()
        .with_file("/outside/rules", "not granted")
        .with_link("/repo/AGENTS.md", "/outside/rules");
    let request = InstructionDiscovery::workspace_root(Path::new("/repo"), &["AGENTS.md"]);
    assert!(discover(&files, &request).is_empty());
}

#[test]
fn untrusted_project_guidance_cannot_arrive_through_a_user_file_link() {
    let workspace = Path::new("/repo");
    let user = Path::new("/user/AGENTS.md");
    let files = MemoryFileSystem::new()
        .with_file("/repo/AGENTS.md", "untrusted")
        .with_link(user, "/repo/AGENTS.md");
    let mut policy = InstructionDiscovery::workspace_root(workspace, &["AGENTS.md"]);
    policy.trust = InstructionTrust::Untrusted;
    policy.user_file = Some(user);
    policy.grant = InstructionGrant::of([workspace.to_owned(), user.to_owned()]);
    assert!(discover(&files, &policy).is_empty());
}
