use std::path::{Path, PathBuf};

use futures_executor::block_on;
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host_native::NativeFileSystem;

use super::{
    Opening, OpeningContext, OpeningDocs, OpeningFacts, OpeningKind, OpeningModel, SkillCollision, SkillRoot,
    compose_opening,
};
use crate::instructions::{
    InstructionDiscovery, InstructionGrant, InstructionOrigin, InstructionTrust, InstructionWalk,
};

fn compose(files: &MemoryFileSystem, discovery: &InstructionDiscovery<'_>, opening: &Opening<'_>) -> OpeningContext {
    block_on(compose_opening(files, discovery, opening)).expect("granted opening files read")
}

fn facts<'a>(cwd: &'a Path, tools: &'a [&'a str]) -> OpeningFacts<'a> {
    OpeningFacts {
        cwd,
        date: Some("2026-12-13"),
        os: Some("macos"),
        arch: Some("aarch64"),
        shell: Some("zsh"),
        git_root: Some(cwd),
        model: Some(OpeningModel {
            id: "synthetic-reasoner",
            name: "Reasoner",
            provider: "offline",
        }),
        tools,
        docs: None,
        integrations: &[],
        include_environment: true,
    }
}

fn first_user<'a>(cwd: &'a Path, skill_roots: &'a [SkillRoot], integrations: &'a [&'a str]) -> Opening<'a> {
    Opening {
        kind: OpeningKind::FirstUser,
        collision: SkillCollision::LaterWins,
        max_instruction_chars: Some(40_000),
        facts: OpeningFacts {
            integrations,
            ..facts(cwd, &["bash"])
        },
        skill_roots,
        replace_candidates: &[],
        append_candidates: &[],
    }
}

fn system_sections<'a>(
    cwd: &'a Path,
    skill_roots: &'a [SkillRoot],
    replace: &'a [PathBuf],
    append: &'a [PathBuf],
    docs: Option<OpeningDocs<'a>>,
) -> Opening<'a> {
    Opening {
        kind: OpeningKind::SystemSections,
        collision: SkillCollision::FirstWins,
        max_instruction_chars: None,
        facts: OpeningFacts {
            include_environment: false,
            docs,
            ..facts(cwd, &["read", "bash", "edit", "write"])
        },
        skill_roots,
        replace_candidates: replace,
        append_candidates: append,
    }
}

fn trusted_walk<'a>(
    workspace: &'a Path,
    cwd: &'a Path,
    names: &'a [&'a str],
    walk: InstructionWalk,
) -> InstructionDiscovery<'a> {
    InstructionDiscovery {
        workspace,
        cwd: Some(cwd),
        project_root: Some(workspace),
        user_file: None,
        agent_dir: None,
        grant: InstructionGrant::only(workspace),
        trust: InstructionTrust::Trusted,
        walk,
        project_names: names,
        strip_bom: walk == InstructionWalk::AncestorsFromCwd,
        shadows: &[],
    }
}

fn skill_file(name: &str, description: &str, disabled: bool) -> String {
    let flag = if disabled { "true" } else { "false" };
    format!("---\nname: {name}\ndescription: {description}\ndisable-model-invocation: {flag}\n---\nDo the task.\n")
}

#[test]
fn a_first_user_opening_names_the_working_directory() {
    let files = MemoryFileSystem::new();
    let cwd = Path::new("/synthetic/workspace/pkg");
    let workspace = Path::new("/synthetic/workspace");
    let discovery = trusted_walk(
        workspace,
        cwd,
        &["AGENTS.md", "CLAUDE.md"],
        InstructionWalk::ProjectRootToCwd,
    );
    let opening = first_user(cwd, &[], &[]);

    let composed = compose(&files, &discovery, &opening);
    let prefix = composed.first_user_prefix();

    assert!(prefix.contains("<context>"), "{prefix}");
    assert!(prefix.contains("<environment>"), "{prefix}");
    assert!(prefix.contains("cwd: /synthetic/workspace/pkg"), "{prefix}");
    assert!(!prefix.contains("2026-12-13") || prefix.contains("date:"), "{prefix}");
    assert_eq!(composed.system_prompt(), None);
}

#[test]
fn granted_user_and_trusted_project_guidance_appear_in_walk_order() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/.freehand/AGENTS.md", "user rule\n")
        .with_file("/synthetic/workspace/AGENTS.md", "root rule\n")
        .with_file("/synthetic/workspace/pkg/CLAUDE.md", "pkg rule\n");
    let user = Path::new("/home/dev/.freehand/AGENTS.md");
    let workspace = Path::new("/synthetic/workspace");
    let cwd = Path::new("/synthetic/workspace/pkg");
    let mut discovery = trusted_walk(
        workspace,
        cwd,
        &["AGENTS.md", "CLAUDE.md"],
        InstructionWalk::ProjectRootToCwd,
    );
    discovery.user_file = Some(user);
    discovery.grant = InstructionGrant::of([workspace.to_path_buf(), user.to_path_buf()]);
    let opening = first_user(cwd, &[], &[]);

    let prefix = compose(&files, &discovery, &opening).first_user_prefix().to_owned();
    let user_at = prefix.find("user rule").expect("user guidance");
    let root_at = prefix.find("root rule").expect("root guidance");
    let pkg_at = prefix.find("pkg rule").expect("nested guidance");

    assert!(prefix.contains("user_instructions"), "{prefix}");
    assert!(prefix.contains("project_instructions"), "{prefix}");
    assert!(user_at < root_at && root_at < pkg_at, "{prefix}");
}

#[test]
fn an_ungranted_user_file_is_not_read_into_the_opening() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/.freehand/AGENTS.md", "secret user rule\n")
        .with_refused("/home/dev/.freehand/AGENTS.md")
        .with_file("/synthetic/workspace/AGENTS.md", "root rule\n");
    let user = Path::new("/home/dev/.freehand/AGENTS.md");
    let workspace = Path::new("/synthetic/workspace");
    let mut discovery = trusted_walk(
        workspace,
        workspace,
        &["AGENTS.md", "CLAUDE.md"],
        InstructionWalk::ProjectRootToCwd,
    );
    discovery.user_file = Some(user);
    let opening = first_user(workspace, &[], &[]);

    let prefix = compose(&files, &discovery, &opening).first_user_prefix().to_owned();

    assert!(!prefix.contains("secret user rule"), "{prefix}");
    assert!(prefix.contains("root rule"), "{prefix}");
}

#[test]
fn an_untrusted_opening_keeps_environment_and_user_guidance_and_drops_project_files() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/.freehand/AGENTS.md", "user rule\n")
        .with_file("/synthetic/workspace/AGENTS.md", "project rule\n")
        .with_file(
            "/synthetic/workspace/.freehand/skills/hidden/SKILL.md",
            skill_file("hidden", "project skill", false),
        );
    let user = Path::new("/home/dev/.freehand/AGENTS.md");
    let workspace = Path::new("/synthetic/workspace");
    let mut discovery = trusted_walk(
        workspace,
        workspace,
        &["AGENTS.md", "CLAUDE.md"],
        InstructionWalk::ProjectRootToCwd,
    );
    discovery.user_file = Some(user);
    discovery.trust = InstructionTrust::Untrusted;
    discovery.grant = InstructionGrant::of([workspace.to_path_buf(), user.to_path_buf()]);
    let roots = [SkillRoot {
        directory: PathBuf::from("/synthetic/workspace/.freehand/skills"),
        origin: InstructionOrigin::Project,
    }];
    let opening = first_user(workspace, &roots, &[]);

    let prefix = compose(&files, &discovery, &opening).first_user_prefix().to_owned();

    assert!(prefix.contains("<environment>"), "{prefix}");
    assert!(prefix.contains("user rule"), "{prefix}");
    assert!(!prefix.contains("project rule"), "{prefix}");
    assert!(!prefix.contains("hidden"), "{prefix}");
}

#[test]
fn a_long_guidance_file_is_cut_and_names_the_complete_path() {
    let body = "g".repeat(40_010);
    let files = MemoryFileSystem::new().with_file("/synthetic/workspace/AGENTS.md", &body);
    let workspace = Path::new("/synthetic/workspace");
    let discovery = trusted_walk(
        workspace,
        workspace,
        &["AGENTS.md", "CLAUDE.md"],
        InstructionWalk::ProjectRootToCwd,
    );
    let opening = first_user(workspace, &[], &[]);

    let prefix = compose(&files, &discovery, &opening).first_user_prefix().to_owned();

    assert!(prefix.contains("/synthetic/workspace/AGENTS.md"), "{prefix}");
    assert!(prefix.contains("complete file:"), "{prefix}");
    let start = prefix.find("<project_instructions").expect("guidance block");
    assert!(
        prefix[start..].matches('g').count() <= 40_000,
        "cut guidance kept too many characters"
    );
}

#[test]
fn skill_discovery_skips_regular_files_alongside_skill_directories() {
    let directory = tempfile::tempdir().expect("temporary workspace");
    let workspace = directory.path().canonicalize().expect("workspace path");
    let skills = workspace.join(".agents/skills");
    let review = skills.join("review");
    let files = NativeFileSystem;
    files.create_dir_all(&review).expect("skill directory");
    block_on(files.write(&skills.join(".gitignore"), b"local-*\n")).expect("regular file");
    let text = skill_file("review", "reviews a change", false);
    block_on(files.write(&review.join("SKILL.md"), text.as_bytes())).expect("skill file");
    let discovery = InstructionDiscovery::workspace_root(&workspace, &["AGENTS.md"]);
    let roots = [SkillRoot {
        directory: skills,
        origin: InstructionOrigin::Project,
    }];
    let opening = first_user(&workspace, &roots, &[]);

    let composed = block_on(compose_opening(&files, &discovery, &opening)).expect("mixed skill directory");

    assert!(composed.first_user_prefix().contains("reviews a change"));
}

#[test]
fn a_disabled_winner_hides_earlier_or_later_copies_of_the_same_skill() {
    let workspace = Path::new("/synthetic/workspace");
    let discovery = trusted_walk(workspace, workspace, &["AGENTS.md"], InstructionWalk::ProjectRootToCwd);
    let roots = ["first", "second"].map(|name| SkillRoot {
        directory: workspace.join(name),
        origin: InstructionOrigin::Project,
    });
    for (collision, first_disabled) in [(SkillCollision::FirstWins, true), (SkillCollision::LaterWins, false)] {
        let files = MemoryFileSystem::new()
            .with_file(
                workspace.join("first/review/SKILL.md"),
                skill_file("review", "first copy", first_disabled),
            )
            .with_file(
                workspace.join("second/review/SKILL.md"),
                skill_file("review", "other copy", !first_disabled),
            );
        let mut opening = first_user(workspace, &roots, &[]);
        opening.collision = collision;
        assert!(
            !compose(&files, &discovery, &opening)
                .first_user_prefix()
                .contains("<skills>")
        );
    }
}

#[test]
fn eligible_first_user_skills_are_listed_and_disabled_skills_are_omitted() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/synthetic/home/skills/review/SKILL.md",
            skill_file("synthetic-review", "reviews a change", false),
        )
        .with_file(
            "/synthetic/home/skills/secret/SKILL.md",
            skill_file("secret-skill", "stays hidden", true),
        );
    let workspace = Path::new("/synthetic/workspace");
    let home_skills = PathBuf::from("/synthetic/home/skills");
    let mut discovery = trusted_walk(
        workspace,
        workspace,
        &["AGENTS.md", "CLAUDE.md"],
        InstructionWalk::ProjectRootToCwd,
    );
    discovery.grant = InstructionGrant::of([workspace.to_path_buf(), home_skills.clone()]);
    let roots = [SkillRoot {
        directory: home_skills,
        origin: InstructionOrigin::User,
    }];
    let opening = first_user(workspace, &roots, &[]);

    let prefix = compose(&files, &discovery, &opening).first_user_prefix().to_owned();

    assert!(prefix.contains("<skills>"), "{prefix}");
    assert!(prefix.contains("synthetic-review"), "{prefix}");
    assert!(prefix.contains("reviews a change"), "{prefix}");
    assert!(prefix.contains("/synthetic/home/skills/review/SKILL.md"), "{prefix}");
    assert!(!prefix.contains("secret-skill"), "{prefix}");
}

#[test]
fn a_system_opening_emits_tool_rule_model_and_cwd_sections_without_date_or_os() {
    let files = MemoryFileSystem::new().with_file("/synthetic/workspace/pkg/AGENTS.md", "pkg rule\n");
    let workspace = Path::new("/synthetic/workspace");
    let cwd = Path::new("/synthetic/workspace/pkg");
    let discovery = trusted_walk(
        workspace,
        cwd,
        &["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"],
        InstructionWalk::AncestorsFromCwd,
    );
    let opening = system_sections(cwd, &[], &[], &[], None);

    let prompt = compose(&files, &discovery, &opening)
        .system_prompt()
        .expect("system sections")
        .to_owned();

    for section in [
        "<preamble>",
        "<tools>",
        "<rules>",
        "<project_context>",
        "<model>",
        "<cwd>",
    ] {
        assert!(prompt.contains(section), "missing {section} in {prompt}");
    }
    assert!(prompt.contains("/synthetic/workspace/pkg"), "{prompt}");
    assert!(!prompt.contains('\\') || cfg!(not(windows)), "{prompt}");
    assert!(!prompt.contains("2026-12-13"), "{prompt}");
    assert!(!prompt.contains("macos"), "{prompt}");
    assert!(prompt.contains("pkg rule"), "{prompt}");
    let preamble = prompt.find("<preamble>").unwrap();
    let tools = prompt.find("<tools>").unwrap();
    let rules = prompt.find("<rules>").unwrap();
    let project = prompt.find("<project_context>").unwrap();
    let model = prompt.find("<model>").unwrap();
    let cwd_at = prompt.find("<cwd>").unwrap();
    assert!(preamble < tools && tools < rules && rules < project && project < model && model < cwd_at);
}

#[test]
fn a_replacement_file_drops_the_default_tool_sections() {
    let files = MemoryFileSystem::new().with_file("/synthetic/workspace/.pi/SYSTEM.md", "replacement preamble\n");
    let workspace = Path::new("/synthetic/workspace");
    let discovery = trusted_walk(workspace, workspace, &["AGENTS.md"], InstructionWalk::AncestorsFromCwd);
    let replace = [PathBuf::from("/synthetic/workspace/.pi/SYSTEM.md")];
    let opening = system_sections(workspace, &[], &replace, &[], None);

    let prompt = compose(&files, &discovery, &opening)
        .system_prompt()
        .expect("system sections")
        .to_owned();

    assert!(prompt.contains("replacement preamble"), "{prompt}");
    assert!(!prompt.contains("<tools>"), "{prompt}");
    assert!(!prompt.contains("<rules>"), "{prompt}");
}

#[test]
fn an_append_file_adds_an_addendum_section() {
    let files = MemoryFileSystem::new().with_file("/synthetic/workspace/.pi/APPEND_SYSTEM.md", "extra rule\n");
    let workspace = Path::new("/synthetic/workspace");
    let discovery = trusted_walk(workspace, workspace, &["AGENTS.md"], InstructionWalk::AncestorsFromCwd);
    let append = [PathBuf::from("/synthetic/workspace/.pi/APPEND_SYSTEM.md")];
    let opening = system_sections(workspace, &[], &[], &append, None);

    let prompt = compose(&files, &discovery, &opening)
        .system_prompt()
        .expect("system sections")
        .to_owned();

    assert!(prompt.contains("<addendum>"), "{prompt}");
    assert!(prompt.contains("extra rule"), "{prompt}");
}

#[test]
fn system_skills_require_a_reader_and_omit_disabled_entries() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/synthetic/workspace/.pi/skills/local-skill/SKILL.md",
            skill_file("local-skill", "does local work", false),
        )
        .with_file(
            "/synthetic/workspace/.pi/skills/hidden/SKILL.md",
            skill_file("hidden-skill", "hidden", true),
        );
    let workspace = Path::new("/synthetic/workspace");
    let discovery = trusted_walk(workspace, workspace, &["AGENTS.md"], InstructionWalk::AncestorsFromCwd);
    let roots = [SkillRoot {
        directory: PathBuf::from("/synthetic/workspace/.pi/skills"),
        origin: InstructionOrigin::Project,
    }];
    let opening = system_sections(workspace, &roots, &[], &[], None);

    let prompt = compose(&files, &discovery, &opening)
        .system_prompt()
        .expect("system sections")
        .to_owned();

    assert!(prompt.contains("<skills>"), "{prompt}");
    assert!(prompt.contains("local-skill"), "{prompt}");
    assert!(prompt.contains("does local work"), "{prompt}");
    assert!(
        prompt.contains("/synthetic/workspace/.pi/skills/local-skill/SKILL.md"),
        "{prompt}"
    );
    assert!(!prompt.contains("hidden-skill"), "{prompt}");
}

#[test]
fn granted_docs_paths_appear_in_the_docs_section() {
    let files = MemoryFileSystem::new();
    let workspace = Path::new("/synthetic/workspace");
    let discovery = trusted_walk(workspace, workspace, &["AGENTS.md"], InstructionWalk::AncestorsFromCwd);
    let docs = OpeningDocs {
        readme: Path::new("/opt/pi/README.md"),
        docs: Path::new("/opt/pi/docs"),
        examples: Path::new("/opt/pi/examples"),
    };
    let opening = system_sections(workspace, &[], &[], &[], Some(docs));

    let prompt = compose(&files, &discovery, &opening)
        .system_prompt()
        .expect("system sections")
        .to_owned();

    assert!(prompt.contains("<docs>"), "{prompt}");
    assert!(prompt.contains("/opt/pi/README.md"), "{prompt}");
    assert!(prompt.contains("/opt/pi/docs"), "{prompt}");
    assert!(prompt.contains("/opt/pi/examples"), "{prompt}");
}

#[test]
fn renderers_receive_only_trusted_granted_inputs() {
    let workspace = Path::new("/synthetic/workspace");
    let files = MemoryFileSystem::new()
        .with_file(workspace.join("AGENTS.md"), "project")
        .with_file(workspace.join("system"), "replacement")
        .with_file("/ungranted/append", "outside");
    let mut discovery = trusted_walk(workspace, workspace, &["AGENTS.md"], InstructionWalk::ProjectRootToCwd);
    let replace = [workspace.join("system")];
    let append = [PathBuf::from("/ungranted/append")];
    let mut opening = system_sections(workspace, &[], &replace, &append, None);
    opening.kind = OpeningKind::RenderedSystem(|_, guidance, _, custom, extra| {
        assert!(extra.is_none());
        format!("{} {}", guidance.len(), custom.unwrap_or("default"))
    });
    assert_eq!(
        compose(&files, &discovery, &opening).system_prompt(),
        Some("1 replacement")
    );
    discovery.trust = InstructionTrust::Untrusted;
    assert_eq!(compose(&files, &discovery, &opening).system_prompt(), Some("0 default"));
    opening.kind =
        OpeningKind::RenderedFirstUser(|_, guidance, skills| format!("{}:{} ", guidance.len(), skills.len()));
    assert_eq!(
        compose(&files, &discovery, &opening).apply_first_prompt("question"),
        "0:0 question"
    );
}
