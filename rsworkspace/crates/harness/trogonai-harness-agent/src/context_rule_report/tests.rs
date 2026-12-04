use std::path::Path;

use super::relative_path;

const ROOT: &str = "/home/dev/repo";
const HOME: &[&str] = &["/home/dev"];

#[test]
fn a_file_inside_the_workspace_is_relative_to_it() {
    assert_eq!(
        relative_path("/home/dev/repo/crates/lex/AGENTS.md", Path::new(ROOT), HOME),
        "crates/lex/AGENTS.md"
    );
}

#[test]
fn a_file_above_the_workspace_climbs_to_it() {
    assert_eq!(
        relative_path("/home/dev/AGENTS.md", Path::new(ROOT), HOME),
        "../AGENTS.md"
    );
    assert_eq!(
        relative_path("/home/AGENTS.md", Path::new(ROOT), HOME),
        "../../AGENTS.md"
    );
}

#[test]
fn a_file_under_home_elsewhere_starts_at_home() {
    assert_eq!(
        relative_path("/home/dev/.trogonai-agent/AGENTS.md", Path::new(ROOT), HOME),
        "~/.trogonai-agent/AGENTS.md"
    );
}

#[test]
fn a_file_anywhere_else_keeps_only_its_name() {
    assert_eq!(
        relative_path("/srv/build/AGENTS.md", Path::new(ROOT), HOME),
        "AGENTS.md"
    );
    assert_eq!(relative_path("/srv/build/AGENTS.md", Path::new(ROOT), &[]), "AGENTS.md");
}

#[test]
fn a_label_that_is_not_a_path_is_kept() {
    assert_eq!(relative_path("HOME", Path::new(ROOT), HOME), "HOME");
}

#[test]
fn the_workspace_itself_is_a_dot() {
    assert_eq!(relative_path(ROOT, Path::new(ROOT), HOME), ".");
}

#[test]
fn a_relative_or_climbing_path_keeps_only_its_name() {
    assert_eq!(
        relative_path("../../secret/AGENTS.md", Path::new(ROOT), HOME),
        "AGENTS.md"
    );
    assert_eq!(
        relative_path("/home/dev/repo/../../../srv/AGENTS.md", Path::new(ROOT), HOME),
        "AGENTS.md"
    );
    assert_eq!(relative_path("crates/lex.rs", Path::new(ROOT), HOME), "lex.rs");
    assert_eq!(relative_path("crates/lex/", Path::new(ROOT), HOME), "lex");
    assert_eq!(
        relative_path(r"C:\Users\dev\AGENTS.md", Path::new(ROOT), HOME),
        "AGENTS.md"
    );
}

#[test]
fn a_root_home_or_workspace_names_no_location() {
    assert_eq!(
        relative_path("/srv/build/AGENTS.md", Path::new(ROOT), &["/"]),
        "AGENTS.md"
    );
    assert_eq!(relative_path("/srv/build/AGENTS.md", Path::new("/"), HOME), "AGENTS.md");
}

#[test]
fn home_itself_is_a_tilde() {
    assert_eq!(relative_path("/home/dev", Path::new(ROOT), HOME), "~");
}

#[test]
fn a_file_under_any_spelling_of_home_starts_at_home() {
    let homes = ["/private/home/dev", "/home/dev"];
    assert_eq!(
        relative_path(
            "/private/home/dev/.trogonai-agent/AGENTS.md",
            Path::new("/srv/repo"),
            &homes
        ),
        "~/.trogonai-agent/AGENTS.md"
    );
}
