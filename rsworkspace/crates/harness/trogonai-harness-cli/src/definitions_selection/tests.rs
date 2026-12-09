//! Unit tests for the `definitions_selection` module.

use trogonai_harness_agent::builtin_prompt::SAFETY_SECTION;
use trogonai_harness_host::MapEnvironment;

use super::*;

fn naming(directory: &Path) -> MapEnvironment {
    MapEnvironment::new().with(VARIABLE, directory.display().to_string())
}

#[test]
fn nothing_set_selects_no_definition() {
    assert!(resolve(&MapEnvironment::new()).unwrap().is_none());
    assert!(resolve(&MapEnvironment::new().with(VARIABLE, "  ")).unwrap().is_none());
}

#[test]
fn a_directory_replaces_the_parts_it_has_files_for() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("safety.md"),
        "# House rules\n\n- Never touch main.\n",
    )
    .unwrap();
    std::fs::write(directory.path().join("turn-guidance.md"), "").unwrap();

    let policy = resolve(&naming(directory.path())).unwrap().unwrap().policy();

    assert!(policy.system_prompt().starts_with("# Identity and context"));
    assert!(policy.system_prompt().contains("- Never touch main."));
    assert!(!policy.system_prompt().contains(SAFETY_SECTION.trim_end()));
    assert!(policy.turn_guidance().is_empty());
}

#[test]
fn a_missing_directory_fails_the_launch() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("absent");

    let error = resolve(&naming(&missing)).unwrap_err();

    assert!(error.starts_with("TROGONAI_AGENT_DEFINITIONS: "), "{error}");
    assert!(error.contains("is not a directory"), "{error}");
}

#[test]
fn an_unreadable_part_fails_the_launch() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("identity.md"), [0xff, 0xfe]).unwrap();

    let error = resolve(&naming(directory.path())).unwrap_err();

    assert!(error.contains("\"identity\" is not UTF-8 text"), "{error}");
}
