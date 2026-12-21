use super::*;
use crate::test_artifacts::component_artifact;

#[test]
fn a_component_path_must_name_something() {
    assert_eq!(ToolComponentPath::new(""), Err(EmptyToolComponentPathError));
    assert_eq!(
        ToolComponentPath::new("tool.wasm").expect("path").as_path(),
        Path::new("tool.wasm")
    );
}

#[test]
fn embedded_bytes_that_are_not_a_component_are_refused_by_name() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let error = runtime
        .block_on(CompiledToolRoles::load_embedded(
            &[EmbeddedComponent::new("carried-tool.wasm", b"not a component")],
            None,
        ))
        .expect_err("bytes that are not a component are refused");
    assert!(
        error
            .to_string()
            .starts_with("tool component carried-tool.wasm refused: "),
        "{error}"
    );
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "that the message a person reads names the cause is the contract under test"
    )
)]
fn a_component_that_does_not_load_says_why() {
    let missing = tempfile::tempdir().expect("a directory").path().join("missing.wasm");
    let cause = std::fs::read(&missing).expect_err("no such file").to_string();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let error = runtime
        .block_on(CompiledToolRoles::load(&[
            ToolComponentPath::new(missing).expect("a path")
        ]))
        .expect_err("a missing component is refused")
        .to_string();
    assert!(error.contains(&cause), "the system's error is missing from: {error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[test]
fn embedded_components_are_admitted_as_their_files_are() {
    let names = ["trogonai-write-tool.wasm", "trogonai-edit-tool.wasm"];
    let files = names.map(|name| component_artifact(name).expect("not built; run mise run harness:components"));
    let bytes = files
        .each_ref()
        .map(|file| std::fs::read(file).expect("a built component"));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let embedded: Vec<EmbeddedComponent<'_>> = names
        .iter()
        .zip(&bytes)
        .map(|(name, bytes)| EmbeddedComponent::new(name, bytes))
        .collect();
    let from_bytes = runtime
        .block_on(CompiledToolRoles::load_embedded(&embedded, None))
        .expect("the components load from bytes");
    let paths = files.map(|file| ToolComponentPath::new(file).expect("a path"));
    let from_files = runtime
        .block_on(CompiledToolRoles::load(&paths))
        .expect("the components load from files");
    assert_eq!(
        from_bytes.names().collect::<Vec<_>>(),
        from_files.names().collect::<Vec<_>>()
    );

    // With a cache, the compiled code is kept on disk and a second load
    // of the same bytes admits the same tools from it.
    let cache = std::env::temp_dir().join(format!("trogonai-tool-component-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    for _ in 0..2 {
        let cached = runtime
            .block_on(CompiledToolRoles::load_embedded(&embedded, Some(&cache)))
            .expect("the components load through the cache");
        assert_eq!(
            cached.names().collect::<Vec<_>>(),
            from_files.names().collect::<Vec<_>>()
        );
    }
    let kept = walk_files(&cache);
    let _ = std::fs::remove_dir_all(&cache);
    assert!(kept > 0, "compiled code is kept in the cache directory");

    // The same name twice is refused, as it is from files.
    let twice = [embedded[0], embedded[0]];
    let error = runtime
        .block_on(CompiledToolRoles::load_embedded(&twice, None))
        .expect_err("a duplicate tool is refused");
    assert!(error.to_string().contains("already provided"), "{error}");
}

/// How many files are under `directory`, at any depth.
fn walk_files(directory: &Path) -> usize {
    std::fs::read_dir(directory).map_or(0, |entries| {
        entries
            .flatten()
            .map(|entry| {
                let path = entry.path();
                if path.is_dir() { walk_files(&path) } else { 1 }
            })
            .sum()
    })
}

fn preview(kind: MutationKind, path: &str) -> MutationPreview {
    MutationPreview {
        kind,
        affected: vec![(WORKSPACE_ID.to_owned(), path.to_owned())],
        diff: String::new(),
        truncated: false,
    }
}

#[test]
fn a_directory_role_may_create_exactly_its_approved_path() {
    let policy = approved_path_policy(r#"{"path":"a/b"}"#, None, ApprovedEntry::Directory);
    assert!(policy(&preview(MutationKind::CreateDirectory, "a/b")));
    assert!(policy(&preview(MutationKind::CreateDirectory, "a")));
    assert!(!policy(&preview(MutationKind::CreateDirectory, "a/b/c")));
    assert!(!policy(&preview(MutationKind::CreateDirectory, "other")));
    // Declaring a directory gives up writing a file at the path.
    assert!(!policy(&preview(MutationKind::Create, "a/b")));
    assert!(!policy(&preview(MutationKind::Replace, "a/b")));
    assert!(!policy(&preview(MutationKind::Remove, "a/b")));
}

fn pair(kind: MutationKind, source: &str, destination: &str) -> MutationPreview {
    MutationPreview {
        kind,
        affected: vec![
            (WORKSPACE_ID.to_owned(), source.to_owned()),
            (WORKSPACE_ID.to_owned(), destination.to_owned()),
        ],
        diff: String::new(),
        truncated: false,
    }
}

#[test]
fn a_move_role_may_move_exactly_its_approved_pair_and_make_the_destination_parents() {
    let policy = approved_path_policy(
        r#"{"old_path":"a/old.txt","new_path":"b/c/new.txt"}"#,
        None,
        ApprovedEntry::Move,
    );
    assert!(policy(&pair(MutationKind::Rename, "a/old.txt", "b/c/new.txt")));
    assert!(policy(&preview(MutationKind::CreateDirectory, "b/c")));
    assert!(policy(&preview(MutationKind::CreateDirectory, "b")));
    // Not the other way round, not elsewhere, and not as another change.
    assert!(!policy(&pair(MutationKind::Rename, "b/c/new.txt", "a/old.txt")));
    assert!(!policy(&pair(MutationKind::Rename, "a/old.txt", "b/c/other.txt")));
    assert!(!policy(&pair(MutationKind::Copy, "a/old.txt", "b/c/new.txt")));
    assert!(!policy(&preview(MutationKind::CreateDirectory, "a")));
    assert!(!policy(&preview(MutationKind::CreateDirectory, "b/c/new.txt")));
    assert!(!policy(&preview(MutationKind::Remove, "a/old.txt")));
    assert!(!policy(&preview(MutationKind::Create, "b/c/new.txt")));
}

#[test]
fn a_copy_role_may_copy_exactly_its_approved_pair_and_nothing_else() {
    let policy = approved_path_policy(
        r#"{"source":"a.txt","destination":"out/a.txt"}"#,
        None,
        ApprovedEntry::Copy,
    );
    assert!(policy(&pair(MutationKind::Copy, "a.txt", "out/a.txt")));
    assert!(policy(&preview(MutationKind::CreateDirectory, "out")));
    assert!(!policy(&pair(MutationKind::Copy, "out/a.txt", "a.txt")));
    assert!(!policy(&pair(MutationKind::Rename, "a.txt", "out/a.txt")));
    assert!(!policy(&preview(MutationKind::Replace, "out/a.txt")));
    assert!(!policy(&preview(MutationKind::Remove, "a.txt")));
}

#[test]
fn a_two_path_role_missing_either_path_is_refused_everything() {
    let policy = approved_path_policy(r#"{"old_path":"a.txt"}"#, None, ApprovedEntry::Move);
    assert!(!policy(&pair(MutationKind::Rename, "a.txt", "b.txt")));
    assert!(!policy(&preview(MutationKind::CreateDirectory, "b")));
}

#[test]
fn only_a_declared_move_or_copy_may_move_or_copy() {
    for entry in [ApprovedEntry::File, ApprovedEntry::Directory, ApprovedEntry::Removal] {
        let policy = approved_path_policy(r#"{"path":"a.txt"}"#, None, entry);
        assert!(!policy(&pair(MutationKind::Rename, "a.txt", "b.txt")), "{entry:?}");
        assert!(!policy(&pair(MutationKind::Copy, "a.txt", "b.txt")), "{entry:?}");
    }
}

#[test]
fn a_removal_role_may_remove_exactly_its_approved_path_and_create_nothing() {
    let policy = approved_path_policy(r#"{"path":"a/old.txt"}"#, None, ApprovedEntry::Removal);
    assert!(policy(&preview(MutationKind::Remove, "a/old.txt")));
    assert!(!policy(&preview(MutationKind::Remove, "a")));
    assert!(!policy(&preview(MutationKind::Remove, "a/other.txt")));
    assert!(!policy(&preview(MutationKind::Create, "a/old.txt")));
    assert!(!policy(&preview(MutationKind::Replace, "a/old.txt")));
    assert!(!policy(&preview(MutationKind::CreateDirectory, "a")));
    assert!(!policy(&preview(MutationKind::Rename, "a/old.txt")));
}

#[test]
fn only_a_declared_removal_may_remove_its_approved_path() {
    for entry in [ApprovedEntry::File, ApprovedEntry::Directory] {
        let policy = approved_path_policy(r#"{"path":"a/old.txt"}"#, None, entry);
        assert!(!policy(&preview(MutationKind::Remove, "a/old.txt")), "{entry:?}");
    }
}

#[test]
fn a_file_role_may_not_make_its_approved_path_a_directory() {
    let policy = approved_path_policy(r#"{"path":"a/b/c.txt","content":"x"}"#, None, ApprovedEntry::File);
    assert!(!policy(&preview(MutationKind::CreateDirectory, "a/b/c.txt")));
}

#[test]
fn the_policy_admits_only_the_approved_path_and_its_parents() {
    let policy = approved_path_policy(r#"{"path":"a/b/c.txt","content":"x"}"#, None, ApprovedEntry::File);
    assert!(policy(&preview(MutationKind::Create, "a/b/c.txt")));
    assert!(policy(&preview(MutationKind::Replace, "a/b/c.txt")));
    assert!(policy(&preview(MutationKind::CreateDirectory, "a/b")));
    assert!(policy(&preview(MutationKind::CreateDirectory, "a")));
    assert!(!policy(&preview(MutationKind::CreateDirectory, "a/b/c.txt")));
    assert!(!policy(&preview(MutationKind::Create, "a/b/d.txt")));
    assert!(!policy(&preview(MutationKind::Create, "other.txt")));
    assert!(!policy(&preview(MutationKind::Remove, "a/b/c.txt")));
    assert!(!policy(&preview(MutationKind::Rename, "a/b/c.txt")));
    let mut truncated = preview(MutationKind::Create, "a/b/c.txt");
    truncated.truncated = true;
    assert!(!policy(&truncated));
    assert!(!approved_path_policy("{}", None, ApprovedEntry::File)(&preview(
        MutationKind::Create,
        "a/b/c.txt"
    )));
}

fn terminal_request(command: &str, input: Option<&[u8]>) -> PtyRequest {
    PtyRequest {
        program: "sh".to_owned(),
        args: vec!["-c".to_owned(), command.to_owned()],
        cwd: None,
        env: Default::default(),
        input: input.map(<[u8]>::to_vec),
        has_bootstrap: false,
    }
}

#[test]
fn the_terminal_policy_admits_only_the_approved_command_and_input() {
    let policy = approved_terminal_policy(r#"{"command":"echo hi","input":"yes\n"}"#);
    assert!(policy(&terminal_request("echo hi", Some(b"yes\n"))));
    assert!(!policy(&terminal_request("echo hi", None)));
    assert!(!policy(&terminal_request("echo hi", Some(b"no\n"))));
    assert!(!policy(&terminal_request("echo bye", Some(b"yes\n"))));
    let mut other = terminal_request("echo hi", Some(b"yes\n"));
    other.program = "bash".to_owned();
    assert!(!policy(&other));
    let mut other = terminal_request("echo hi", Some(b"yes\n"));
    other.cwd = Some("sub".to_owned());
    assert!(!policy(&other));
    let mut other = terminal_request("echo hi", Some(b"yes\n"));
    other.env.insert("A".to_owned(), "b".to_owned());
    assert!(!policy(&other));
    let mut other = terminal_request("echo hi", Some(b"yes\n"));
    other.has_bootstrap = true;
    assert!(!policy(&other));
    let plain = approved_terminal_policy(r#"{"command":"echo hi"}"#);
    assert!(plain(&terminal_request("echo hi", None)));
    assert!(!approved_terminal_policy("{}")(&terminal_request("echo hi", None)));
}

#[test]
fn the_desktop_policy_admits_only_the_approved_target() {
    let request = |target: &str| DesktopRequest {
        target: target.to_owned(),
    };
    let policy = approved_target_policy(r#"{"path":"docs/a.txt"}"#);
    assert!(policy(&request("docs/a.txt")));
    assert!(!policy(&request("docs/b.txt")));
    assert!(!policy(&request("/docs/a.txt")));
    assert!(!policy(&request("")));
    assert!(!approved_target_policy("{}")(&request("docs/a.txt")));
    assert!(!approved_target_policy(r#"{"path":""}"#)(&request("")));
}
