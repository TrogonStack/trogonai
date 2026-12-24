use super::*;

fn path(id: &str, relative: &str) -> wit_types::WorkspacePath {
    wit_types::WorkspacePath {
        workspace_id: id.to_owned(),
        relative_path: relative.to_owned(),
    }
}

#[test]
fn a_file_under_its_root_resolves_and_reads_in_ranges() {
    let dir = crate::scratch::TempTree::new("lsp-reads");
    std::fs::write(dir.root().join("a.rs"), b"fn main() {}\n").unwrap();
    let reads = LspReads::new([("w0".to_owned(), dir.root().to_path_buf())]);

    let real = reads.resolve(&path("w0", "a.rs")).unwrap();
    assert_eq!(read_range(&real, 3, 4).unwrap(), b"main");
    assert_eq!(metadata(&real).unwrap().kind, wit_read::EntryKind::File);
}

#[test]
fn a_language_server_cannot_list_a_directory() {
    let dir = crate::scratch::TempTree::new("lsp-reads-list");
    let reads = LspReads::new([("w0".to_owned(), dir.root().to_path_buf())]);
    assert_eq!(
        reads.entries(&path("w0", ""), 10).map(|listed| listed.entries.len()),
        Err(wit_types::WorkspaceError::Unsupported)
    );
}

#[test]
fn a_listing_reader_names_entries_in_order_and_reports_links_as_links() {
    let dir = crate::scratch::TempTree::new("contract-reads-list");
    std::fs::write(dir.root().join("b.rs"), b"b").unwrap();
    std::fs::create_dir(dir.root().join("a")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.root().join("b.rs"), dir.root().join("c")).unwrap();
    let reads = LspReads::listing([("w0".to_owned(), dir.root().to_path_buf())]);

    let listed = reads.entries(&path("w0", ""), 10).unwrap();
    let names: Vec<_> = listed
        .entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.kind))
        .collect();
    let mut expected = vec![
        ("a", wit_read::EntryKind::Directory),
        ("b.rs", wit_read::EntryKind::File),
    ];
    #[cfg(unix)]
    expected.push(("c", wit_read::EntryKind::Symlink));
    assert_eq!(names, expected);
    assert!(!listed.truncated);
}

#[test]
fn a_listing_cut_short_says_so() {
    let dir = crate::scratch::TempTree::new("contract-reads-cut");
    for name in ["a", "b", "c"] {
        std::fs::write(dir.root().join(name), b"x").unwrap();
    }
    let reads = LspReads::listing([("w0".to_owned(), dir.root().to_path_buf())]);
    let listed = reads.entries(&path("w0", ""), 2).unwrap();
    assert_eq!(listed.entries.len(), 2);
    assert!(listed.truncated);
}

#[test]
fn climbing_out_an_unknown_root_or_a_link_out_of_the_root_is_refused() {
    let dir = crate::scratch::TempTree::new("lsp-reads-escape");
    let outside = crate::scratch::TempTree::new("lsp-reads-outside");
    std::fs::write(outside.root().join("secret"), b"x").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.root().join("secret"), dir.root().join("link")).unwrap();
    let reads = LspReads::new([("w0".to_owned(), dir.root().to_path_buf())]);

    assert_eq!(
        reads.resolve(&path("w0", "../secret")),
        Err(wit_types::WorkspaceError::EscapedRoot)
    );
    assert_eq!(
        reads.resolve(&path("w9", "a.rs")),
        Err(wit_types::WorkspaceError::NotFound)
    );
    #[cfg(unix)]
    assert_eq!(
        reads.resolve(&path("w0", "link")),
        Err(wit_types::WorkspaceError::EscapedRoot)
    );
}
