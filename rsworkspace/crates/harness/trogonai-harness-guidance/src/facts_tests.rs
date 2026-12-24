use super::*;

#[test]
fn package_scripts_are_the_keys_of_the_scripts_object() {
    assert_eq!(
        package_scripts(r#"{"scripts":{"build":"tsc","test":"vitest"}}"#),
        Known::Names(["build".to_owned(), "test".to_owned()].into())
    );
    assert_eq!(package_scripts("{"), Known::Unknown);
}

#[test]
fn mise_tasks_come_from_headers_and_dotted_keys() {
    let config = "[tools]\nrust = \"1\"\n\n[tasks.components]\nrun = \"x\"\n\n[tasks.\"lint:fix\"]\nrun = \"y\"\n\n[tasks]\nquick = \"z\"\n";
    assert_eq!(
        mise_config_tasks(config),
        Known::Names(["components", "lint:fix", "quick"].map(str::to_owned).into())
    );
}

#[test]
fn a_mise_config_that_includes_task_files_is_unknown() {
    assert_eq!(
        mise_config_tasks("[task_config]\nincludes = [\"tasks\"]\n"),
        Known::Unknown
    );
}

#[test]
fn a_file_task_is_named_by_its_path() {
    assert_eq!(
        mise_file_task_name(Path::new("lint/fix.sh")).as_deref(),
        Some("lint:fix")
    );
}

#[test]
fn cargo_members_span_lines() {
    let manifest = "[workspace]\nresolver = \"3\"\nmembers = [\n  \"crates/a/*\", # core\n  \"crates/b\",\n]\n";
    assert_eq!(
        cargo_workspace_members(manifest),
        Some(vec!["crates/a/*".to_owned(), "crates/b".to_owned()])
    );
}

#[test]
fn the_package_name_is_read_from_the_package_table() {
    let manifest = "[dependencies]\nname = \"wrong\"\n[package]\nname = \"right\"\n";
    assert_eq!(cargo_package_name(manifest).as_deref(), Some("right"));
}

#[test]
fn only_plain_top_level_names_count_as_ignored_roots() {
    assert_eq!(
        gitignore_roots("/target/\nnode_modules\n*.log\nsrc/gen\n!keep\n"),
        ["node_modules", "target"].map(str::to_owned).into()
    );
}
