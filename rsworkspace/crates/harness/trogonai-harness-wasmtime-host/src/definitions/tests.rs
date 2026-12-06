use trogonai_harness_agent::builtin_prompt::{SAFETY_SECTION, TURN_GUIDANCE, WORKSPACE_SECTION};

use super::*;

fn serve(source: &dyn DefinitionSource, name: &str) -> Result<Option<String>, DefinitionError> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .build()
        .expect("runtime")
        .block_on(source.definition(name.to_owned()))
}

#[test]
fn no_source_serves_nothing_and_the_builtin_source_serves_the_shipped_parts() {
    assert_eq!(serve(&NoDefinitions, "safety"), Ok(None));
    assert_eq!(
        serve(&BuiltinDefinitions, "safety"),
        Ok(Some(SAFETY_SECTION.to_owned()))
    );
    assert_eq!(
        serve(&BuiltinDefinitions, "turn-guidance"),
        Ok(Some(TURN_GUIDANCE.to_owned()))
    );
    assert_eq!(serve(&BuiltinDefinitions, "unknown-part"), Ok(None));
}

#[test]
fn a_directory_replaces_the_parts_it_has_files_for_and_keeps_the_rest() {
    let directory = tempfile::tempdir().expect("tempdir");
    std::fs::write(directory.path().join("safety.md"), "# House rules\n").expect("write");
    std::fs::write(directory.path().join("interaction.md"), "").expect("write");
    let source = DirectoryDefinitions::new(directory.path());

    assert_eq!(serve(&source, "safety"), Ok(Some("# House rules\n".to_owned())));
    assert_eq!(serve(&source, "interaction"), Ok(Some(String::new())));
    assert_eq!(serve(&source, "workspace"), Ok(Some(WORKSPACE_SECTION.to_owned())));
    assert_eq!(serve(&source, "unknown-part"), Ok(None));
}
