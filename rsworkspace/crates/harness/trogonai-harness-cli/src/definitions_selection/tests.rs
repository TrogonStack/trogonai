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

    let policy = resolve(&naming(directory.path())).unwrap().unwrap();

    assert!(policy.shared().system_prompt().starts_with("# Identity and context"));
    assert!(policy.shared().system_prompt().contains("- Never touch main."));
    assert!(!policy.shared().system_prompt().contains(SAFETY_SECTION.trim_end()));
    assert!(policy.shared().turn_guidance().is_empty());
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

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn model(slug: &str) -> ModelId {
    ModelId::new(slug).unwrap()
}

#[test]
fn model_and_family_parts_layer_over_the_directorys_own() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write(&root.join("safety.md"), "base safety");
    write(&root.join("families/anthropic/workspace.md"), "family workspace");
    write(&root.join("families/anthropic/safety.md"), "family safety");
    write(
        &root.join("models/anthropic/claude-opus-5-5/workspace.md"),
        "model workspace",
    );
    write(&root.join("models/local-small-model/turn-guidance.md"), "");
    let gateway = trogonai_harness_types::ProviderId::Gateway;

    let policy = resolve(&naming(root)).unwrap().unwrap();
    let exact = policy.for_route(&gateway, &model("anthropic/claude-opus-5-5"));
    let family = policy.for_route(&gateway, &model("anthropic/claude-haiku-5-5"));
    let local = policy.for_route(&gateway, &model("local-small-model"));
    let other = policy.for_route(&gateway, &model("gpt-5"));

    assert!(exact.system_prompt().contains("model workspace"));
    assert!(exact.system_prompt().contains("family safety"));
    assert!(!exact.system_prompt().contains("family workspace"));
    assert!(family.system_prompt().contains("family workspace"));
    assert!(local.system_prompt().contains("base safety"));
    assert!(local.turn_guidance().is_empty());
    assert!(!other.turn_guidance().is_empty());
    assert_eq!(other.digest(), policy.shared().digest());
}

#[test]
fn a_blank_finish_review_turns_the_review_off_for_that_model_alone() {
    let directory = tempfile::tempdir().unwrap();
    write(&directory.path().join("models/strong-model/finish-review.md"), "\n");
    let gateway = trogonai_harness_types::ProviderId::Gateway;

    let policy = resolve(&naming(directory.path())).unwrap().unwrap();

    assert_eq!(policy.for_route(&gateway, &model("strong-model")).finish_review(), None);
    assert_eq!(
        policy.for_route(&gateway, &model("local-small-model")).finish_review(),
        Some(trogonai_harness_agent::builtin_prompt::FINISH_REVIEW)
    );
}

#[test]
fn an_unreadable_model_part_fails_the_launch() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("models/m")).unwrap();
    std::fs::write(directory.path().join("models/m/identity.md"), [0xff, 0xfe]).unwrap();

    let error = resolve(&naming(directory.path())).unwrap_err();

    assert!(error.contains("\"identity\" is not UTF-8 text"), "{error}");
}
