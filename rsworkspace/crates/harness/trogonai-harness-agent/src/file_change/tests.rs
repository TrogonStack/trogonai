use super::*;

#[test]
fn each_kind_of_change_reads_as_what_happened() {
    let one = ChangedPaths::One("a.txt");
    let two = ChangedPaths::Between {
        from: "a.txt",
        to: "b.txt",
    };
    let cases = [
        (FileChangeKind::Write, one, false, "created a.txt"),
        (FileChangeKind::Write, one, true, "edited a.txt"),
        (FileChangeKind::Edit, one, true, "edited a.txt"),
        (FileChangeKind::CreateDirectory, one, false, "created directory a.txt"),
        (FileChangeKind::Remove, one, true, "removed a.txt"),
        (FileChangeKind::Rename, two, true, "renamed a.txt to b.txt"),
        (FileChangeKind::Copy, two, true, "copied a.txt to b.txt"),
    ];
    for (kind, paths, exists, says) in cases {
        assert_eq!(FileChange::named(kind, paths, exists).to_string(), says);
    }
}

#[test]
fn a_path_cannot_add_a_line_to_the_report() {
    let change = FileChange::named(FileChangeKind::Write, ChangedPaths::One("a\n- removed b"), false);
    assert!(!change.to_string().contains('\n'), "{change}");
    assert!(!change.subject().contains('\n'));
}

#[test]
fn a_change_is_stored_and_read_back_whole() {
    let change = FileChange::Renamed {
        from: ChangedPath::new("a.txt"),
        to: ChangedPath::new("b.txt"),
    };
    let stored = serde_json::to_value(&change).expect("JSON");
    assert_eq!(
        stored,
        serde_json::json!({ "kind": "renamed", "from": "a.txt", "to": "b.txt" })
    );
    assert_eq!(serde_json::from_value::<FileChange>(stored).expect("a change"), change);
}
