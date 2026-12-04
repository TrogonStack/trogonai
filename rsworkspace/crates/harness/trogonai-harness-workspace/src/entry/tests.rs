use super::*;

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/workspace").expect("an absolute root")
}

#[test]
fn a_name_that_is_a_traversal_is_not_an_entry() {
    for refused in ["", ".", ".."] {
        assert!(EntryName::new(refused).is_err(), "`{refused}` is a place");
    }
    assert_eq!(EntryName::new("notes.md").expect("a name").as_os_str(), "notes.md",);
}

#[test]
fn an_input_ending_in_a_traversal_is_refused_before_it_is_collapsed() {
    let refused = PathEntry::parse(&root(), "docs/..");
    assert!(
        matches!(refused, Err(ResolveError::InvalidPath { .. })),
        "`docs/..` names the directory above docs, got {refused:?}",
    );
    assert!(PathEntry::parse(&root(), "docs/.").is_err());
    assert!(
        PathEntry::parse(&root(), "docs/").is_ok(),
        "a trailing separator still names docs"
    );
}

#[test]
fn an_empty_input_is_refused_before_anything_is_resolved() {
    assert!(matches!(PathEntry::parse(&root(), "   \t\n"), Err(ResolveError::Empty),));
}

#[test]
fn an_entry_keeps_the_directory_and_the_name_apart() {
    let entry = PathEntry::parse(&root(), "docs/notes.md").expect("a named entry");
    assert_eq!(entry.parent(), Path::new("/workspace/docs"));
    assert_eq!(entry.name().as_os_str(), "notes.md");
}

#[test]
fn an_input_that_climbs_out_of_the_tree_has_no_directory_to_be_in() {
    let refused = PathEntry::parse(&root(), "/etc");
    let entry = refused.expect("`/etc` is still an entry in `/`");
    assert_eq!(entry.parent(), Path::new("/"));

    assert!(matches!(
        PathEntry::parse(&WorkspaceRoot::new("/").expect("a root"), "/"),
        Err(ResolveError::InvalidPath { .. } | ResolveError::PathOutsideWorkspace(_)),
    ));
}

#[test]
fn the_last_component_is_read_the_way_the_contract_reads_it() {
    assert_eq!(trailing_name("docs/."), ".");
    assert_eq!(trailing_name("docs/.."), "..");
    assert_eq!(trailing_name("docs/"), "docs");
    assert_eq!(trailing_name("docs///"), "docs");
    assert_eq!(trailing_name("/"), "");
    assert_eq!(trailing_name(""), "");
    assert_eq!(trailing_name("notes.md"), "notes.md");
}
