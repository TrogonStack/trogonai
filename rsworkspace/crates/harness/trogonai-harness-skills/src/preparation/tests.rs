use std::path::PathBuf;

use super::*;
use crate::contract::SkillSource;
use crate::diagnostic::{SkillDiagnosticCause, SkillDiagnosticScope};
use crate::invocation::DISCOVERY_MODEL_NOTICE;
use crate::skill::SkillName;

fn limit(max_bytes: usize) -> OutputLimit {
    OutputLimit { max_bytes }
}

fn skill(name: &str, path: &str, description: &str) -> Skill {
    Skill::new(
        SkillName::new(name).expect("test name is usable"),
        description.to_owned(),
        PathBuf::from(path),
        SkillSource::WorkspaceAgents,
    )
    .with_read_authority(PathBuf::from("/skills"))
}

fn diagnostic(path: &str) -> SkillDiagnostic {
    SkillDiagnostic::new(
        path,
        SkillSource::GlobalTrogonai,
        SkillDiagnosticScope::Candidate,
        SkillDiagnosticCause::InvalidMetadata(crate::contract::InvalidMetadataCause::MissingName),
    )
}

#[test]
fn a_location_only_selection_copies_the_skill_and_its_catalog_diagnostics() {
    let skills = [
        skill("workflow", "/skills/first", "first"),
        skill("workflow", "/skills/second", "second"),
    ];
    let diagnostics = [diagnostic("/skills/malformed")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &diagnostics,
    };

    let prepared =
        prepare_identity(catalog, None, Some(Path::new("/skills/first")), limit(4096)).expect("location resolves");

    let CallPreparation::Selected(selected) = prepared else {
        panic!("expected a selection");
    };
    assert_eq!(selected.skill.name().as_str(), "workflow");
    assert_eq!(selected.diagnostics.len(), 1);
    assert_eq!(selected.diagnostics[0].path, PathBuf::from("/skills/malformed"));
    assert_eq!(selected.diagnostics[0].cause, diagnostics[0].cause);
}

#[test]
fn selection_failures_name_the_problem_and_warn_about_the_catalog() {
    let skills = [
        skill("workflow", "/skills/first", "first"),
        skill("workflow", "/skills/second", "second"),
    ];
    let diagnostics = [diagnostic("/skills/malformed")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &diagnostics,
    };

    for (name, location, expected) in [
        (Some("missing"), None, "not found"),
        (Some("workflow"), None, "ambiguous"),
        (Some("other"), Some(Path::new("/skills/first")), "does not match"),
    ] {
        let prepared =
            prepare_identity(catalog, name, location, limit(4096)).expect("failures are returned, not errors");
        let CallPreparation::Failure(failure) = prepared else {
            panic!("expected a failure for {name:?} {location:?}");
        };
        assert!(
            failure.model_output.contains(expected),
            "{name:?} {location:?}: {}",
            failure.model_output
        );
        assert!(
            failure.model_output.starts_with(DISCOVERY_MODEL_NOTICE),
            "{name:?} {location:?}"
        );
        let notice = failure
            .diagnostic_notice
            .as_deref()
            .expect("catalog diagnostic is reported");
        assert!(notice.contains("missing_name"), "{notice}");
        assert!(!failure.model_output.contains("missing_name"));
        if expected == "ambiguous" {
            assert!(failure.model_output.contains("/skills/first"));
            assert!(failure.model_output.contains("/skills/second"));
        }
    }
}

#[test]
fn a_name_without_a_location_requires_one() {
    let catalog = Catalog::default();
    assert!(prepare_identity(catalog, None, None, limit(4096)).is_err());
}
