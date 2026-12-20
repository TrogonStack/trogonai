use std::path::PathBuf;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use crate::contract::SkillSource;
use crate::diagnostic::SkillDiagnosticCause;
use crate::skill::SkillName;

use super::*;

fn limit(max_bytes: usize) -> OutputLimit {
    OutputLimit { max_bytes }
}

fn skill_file(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\nBody.\n")
}

fn entry(path: &str, name: &str) -> Skill {
    Skill::new(
        SkillName::new(name).expect("a name a test wrote"),
        String::from("Deploys things."),
        PathBuf::from(path),
        SkillSource::WorkspaceShared,
    )
}

fn plan<'a>(files: &MemoryFileSystem, catalog: Catalog<'a>, name: &str, location: Option<&str>) -> SkillLoad<'a> {
    let location = location.map(Path::new);
    block_on(plan_skill_load(
        SkillHost::new(files, Some(files)),
        &Tracer::disabled(),
        catalog,
        &SymlinkAuthorities::default(),
        name,
        location,
        Some(limit(4096)),
    ))
}

fn refusal(load: SkillLoad<'_>) -> SkillOutput {
    match load {
        SkillLoad::Refused(SkillExecution::Failure(output)) => output,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn target<'a>(load: SkillLoad<'a>) -> SkillLoadTarget<'a> {
    match load {
        SkillLoad::Read(target) => target,
        other => panic!("expected something to read, got {other:?}"),
    }
}

#[test]
fn a_skill_still_where_the_catalog_left_it_is_handed_over_to_be_read() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Deploys things."),
    );
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };

    let target = target(plan(&files, catalog, "deploy", None));

    assert_eq!(target.skill.name().as_str(), "deploy");
    assert_eq!(
        target.directory.path(),
        Path::new("/work/.trogonai-agent/skills/deploy")
    );
    assert_eq!(target.discovery_notice, None);
}

#[test]
fn a_name_nobody_advertises_is_refused_before_the_disk_is_touched() {
    let files = MemoryFileSystem::new();
    let catalog = Catalog::default();

    let output = refusal(plan(&files, catalog, "deploy", None));

    assert_eq!(output.model_output, missing_skill("deploy", limit(4096)));
    assert_eq!(output.diagnostic_notice, None);
}

#[test]
fn a_name_asked_for_at_a_place_that_advertises_nothing_names_the_place_too() {
    let files = MemoryFileSystem::new();
    let catalog = Catalog::default();

    let output = refusal(plan(
        &files,
        catalog,
        "deploy",
        Some("/work/.trogonai-agent/skills/deploy"),
    ));

    assert_eq!(
        output.model_output,
        exact_skill_not_found("deploy", "/work/.trogonai-agent/skills/deploy", limit(4096))
    );
}

#[test]
fn a_name_two_roots_define_is_refused_rather_than_guessed_between() {
    let files = MemoryFileSystem::new();
    let skills = [
        entry("/work/.trogonai-agent/skills/deploy", "deploy"),
        entry("/home/dev/.trogonai-agent/skills/deploy", "deploy"),
    ];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };

    let output = refusal(plan(&files, catalog, "deploy", None));

    assert_eq!(output.model_output, ambiguous_skill(&skills, "deploy", limit(4096)));
}

#[test]
fn a_place_that_advertises_another_skill_is_refused_as_the_wrong_place() {
    let files = MemoryFileSystem::new();
    let skills = [entry("/work/.trogonai-agent/skills/review", "review")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };

    let output = refusal(plan(
        &files,
        catalog,
        "deploy",
        Some("/work/.trogonai-agent/skills/review"),
    ));

    assert_eq!(
        output.model_output,
        skill_location_mismatch("deploy", "/work/.trogonai-agent/skills/review", limit(4096))
    );
}

#[test]
fn a_skill_removed_since_discovery_is_refused_as_though_it_never_was() {
    let files = MemoryFileSystem::new().with_directory("/work/.trogonai-agent/skills");
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };

    let output = refusal(plan(&files, catalog, "deploy", None));

    assert_eq!(output.model_output, missing_skill("deploy", limit(4096)));
    assert_eq!(output.diagnostic_notice, None);
}

#[test]
fn a_skill_answering_to_another_name_now_says_the_catalog_moved_underneath() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("release", "Releases things."),
    );
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };

    let output = refusal(plan(
        &files,
        catalog,
        "deploy",
        Some("/work/.trogonai-agent/skills/deploy"),
    ));

    assert_eq!(
        output.model_output,
        skill_location_mismatch("deploy", "/work/.trogonai-agent/skills/deploy", limit(4096))
    );
}

#[test]
fn a_renamed_skill_nobody_asked_for_by_place_is_simply_a_name_that_is_gone() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("release", "Releases things."),
    );
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };

    let output = refusal(plan(&files, catalog, "deploy", None));

    assert_eq!(output.model_output, missing_skill("deploy", limit(4096)));
}

#[test]
fn a_skill_gone_unreadable_is_refused_to_the_model_and_reported_to_the_person() {
    let files =
        MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/deploy/SKILL.md", "---\nname: deploy\n");
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };

    let output = refusal(plan(&files, catalog, "deploy", None));

    assert!(output.model_output.starts_with(DISCOVERY_MODEL_NOTICE));
    assert!(
        output
            .diagnostic_notice
            .as_deref()
            .is_some_and(|notice| notice.contains("deploy"))
    );
}

#[test]
fn a_catalog_that_was_not_read_whole_warns_alongside_the_skill_it_did_find() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Deploys things."),
    );
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];
    let diagnostics = [SkillDiagnostic::new(
        Path::new("/work/.trogonai-agent/skills/review"),
        SkillSource::WorkspaceShared,
        SkillDiagnosticScope::Candidate,
        SkillDiagnosticCause::Unreadable,
    )];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &diagnostics,
    };

    let target = target(plan(&files, catalog, "deploy", None));

    assert!(
        target
            .discovery_notice
            .as_deref()
            .is_some_and(|notice| notice.contains("review"))
    );
}

#[test]
fn a_caller_that_named_no_cap_gets_a_refusal_written_at_no_length_at_all() {
    let files = MemoryFileSystem::new();
    let name = "d".repeat(64);
    let catalog = Catalog::default();

    let load = block_on(plan_skill_load(
        SkillHost::new(&files, Some(&files)),
        &Tracer::disabled(),
        catalog,
        &SymlinkAuthorities::default(),
        &name,
        None,
        None,
    ));

    let output = refusal(load);
    assert!(output.model_output.contains(&name));
}
