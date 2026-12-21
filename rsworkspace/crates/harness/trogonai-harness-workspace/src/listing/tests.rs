use super::*;

#[test]
fn a_complete_scan_is_rendered_as_it_stands() {
    let body = render_scanned_listing(
        &root(),
        Path::new("/tmp/workspace/src"),
        vec![ListedEntry::new("main.rs", EntryKind::Other)],
        false,
        &ListingOptions::default(),
    );

    assert_eq!(body, "src:\n- main.rs\n");
}

#[test]
fn a_limited_scan_says_so_before_the_heading() {
    let body = render_scanned_listing(
        &root(),
        Path::new("/tmp/workspace"),
        vec![ListedEntry::new("main.rs", EntryKind::Other)],
        true,
        &ListingOptions::default(),
    );

    assert_eq!(body, format!("{SCAN_LIMITED_NOTICE}\n.:\n- main.rs\n"));
}

#[test]
fn a_limited_scan_of_only_hidden_names_is_not_called_empty() {
    let body = render_scanned_listing(
        &root(),
        Path::new("/tmp/workspace"),
        vec![ListedEntry::new(".git", EntryKind::Directory)],
        true,
        &ListingOptions::default(),
    );

    assert_eq!(
        body,
        format!("{SCAN_LIMITED_NOTICE}\n.:\n(no visible entries in scanned subset)\n")
    );
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/tmp/workspace").expect("static root")
}

fn visible(count: usize) -> Vec<Result<ListedEntry, String>> {
    (0..count)
        .map(|_| Ok(ListedEntry::new("visible.txt", EntryKind::Other)))
        .collect()
}

fn entry_lines(body: &str) -> usize {
    body.lines().filter(|line| line.starts_with("- ")).count()
}

fn render(entries: Vec<Result<ListedEntry, String>>) -> Result<String, ListingFailedError> {
    render_listing(
        &root(),
        Path::new("/tmp/workspace"),
        entries,
        &ListingOptions::default(),
    )
}

#[test]
fn a_directory_the_host_gave_up_on_is_reported_instead_of_shown_short() {
    let entries = vec![
        Ok(ListedEntry::new("partial.txt", EntryKind::Other)),
        Err("InjectedReadFailure".to_owned()),
    ];

    let failure = render(entries).expect_err("the host failed");

    assert_eq!(
        failure.to_string(),
        "Unable to read list directory: /tmp/workspace (InjectedReadFailure)"
    );
}

#[test]
fn a_listing_says_there_is_more_only_once_there_actually_is() {
    let exact = render(visible(DEFAULT_MAX_LIST_ENTRIES)).expect("listed");
    assert!(exact.starts_with(".:\n"));
    assert_eq!(entry_lines(&exact), DEFAULT_MAX_LIST_ENTRIES);
    assert!(!exact.contains("and more entries"));

    let over = render(visible(DEFAULT_MAX_LIST_ENTRIES + 1)).expect("listed");
    assert_eq!(entry_lines(&over), DEFAULT_MAX_LIST_ENTRIES);
    assert!(over.ends_with("... and more entries (showing first 100)\n"));
}

#[test]
fn a_hidden_entry_does_not_spend_one_of_the_shown_slots() {
    let mut entries = vec![
        Ok(ListedEntry::new(".git", EntryKind::Directory)),
        Ok(ListedEntry::new("node_modules", EntryKind::Directory)),
    ];
    entries.extend(visible(DEFAULT_MAX_LIST_ENTRIES));

    let body = render(entries).expect("listed");

    assert_eq!(entry_lines(&body), DEFAULT_MAX_LIST_ENTRIES);
    assert!(!body.contains(".git"));
    assert!(!body.contains("node_modules"));
    assert!(!body.contains("and more entries"));
}

#[test]
fn an_empty_directory_says_so_rather_than_ending_after_its_heading() {
    let body = render(Vec::new()).expect("listed");

    assert_eq!(body, ".:\n(empty)\n");
}

#[test]
fn a_subdirectory_is_named_relative_to_the_workspace() {
    let body = render_listing(
        &root(),
        Path::new("/tmp/workspace/src/core"),
        vec![
            Ok::<_, String>(ListedEntry::new("mod", EntryKind::Directory)),
            Ok(ListedEntry::new("link", EntryKind::SymLink)),
            Ok(ListedEntry::new("main.rs", EntryKind::Other)),
        ],
        &ListingOptions::default(),
    )
    .expect("listed");

    assert_eq!(body, "src/core:\n- mod/\n- link@\n- main.rs\n");
}
