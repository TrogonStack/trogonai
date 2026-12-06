use super::*;

fn check(name: &str) -> DeclaredCheck {
    DeclaredCheck {
        name: name.to_owned(),
        description: "format".to_owned(),
        program: PathBuf::from("/usr/bin/true"),
        args: vec!["--check".to_owned()],
        inputs: vec!["src/lib.rs".to_owned()],
        timeout: Duration::from_secs(5),
    }
}

#[test]
fn a_catalog_refuses_declarations_that_could_reach_outside_the_workspace() {
    for (input, valid) in [
        ("src/lib.rs", true),
        ("../lib.rs", false),
        ("/etc/passwd", false),
        ("src/../lib.rs", false),
        ("./lib.rs", false),
        ("", false),
    ] {
        let mut declared = check("fmt");
        declared.inputs = vec![input.to_owned()];
        assert_eq!(CheckCatalog::new(vec![declared]).is_ok(), valid, "{input:?}");
    }
    let mut relative = check("fmt");
    relative.program = PathBuf::from("rustfmt");
    assert_eq!(
        CheckCatalog::new(vec![relative]),
        Err(DeclaredCheckError::RelativeProgram("fmt".to_owned()))
    );
    assert_eq!(
        CheckCatalog::new(vec![check("fmt"), check("fmt")]),
        Err(DeclaredCheckError::Duplicate("fmt".to_owned()))
    );
    assert!(CheckCatalog::new(vec![check("a/b")]).is_err());
}

#[test]
fn the_process_policy_admits_only_an_exact_declared_command() {
    let catalog = Arc::new(CheckCatalog::new(vec![check("fmt")]).unwrap());
    let policy = declared_command_policy(catalog);
    let exact = ProcessRequest {
        program: "/usr/bin/true".to_owned(),
        args: vec!["--check".to_owned()],
        cwd: None,
        env: BTreeMap::new(),
        has_input: false,
    };
    assert!(policy(&exact));
    let mut other = exact.clone();
    other.args.push("--emit=files".to_owned());
    assert!(!policy(&other));
    let mut other = exact.clone();
    other.program = "/bin/sh".to_owned();
    assert!(!policy(&other));
    let mut other = exact.clone();
    other.cwd = Some("src".to_owned());
    assert!(!policy(&other));
    let mut other = exact.clone();
    other.env.insert("RUSTFMT".to_owned(), "x".to_owned());
    assert!(!policy(&other));
    let mut other = exact;
    other.has_input = true;
    assert!(!policy(&other));
}

#[test]
fn a_receipt_round_trips_and_a_damaged_one_is_no_receipt() {
    let receipt = wit::Receipt {
        fingerprint: ContentHash { sha256: vec![7; 32] },
        exit_code: 0,
        output: "ok".to_owned(),
    };
    let decoded = decode_receipt(&encode_receipt(&receipt)).expect("round trip");
    assert_eq!(decoded.fingerprint.sha256, receipt.fingerprint.sha256);
    assert_eq!(decoded.output, "ok");
    for damaged in [
        &b"{"[..],
        br#"{"version":2,"fingerprint":"00","exit_code":0,"output":""}"#,
        br#"{"version":1,"fingerprint":"0011","exit_code":0,"output":""}"#,
    ] {
        assert!(decode_receipt(damaged).is_none());
    }
}

#[test]
fn a_directory_store_survives_a_new_value_and_replaces_in_place() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("receipts");
    DirectoryCheckReceipts::new(path.clone()).save("fmt", b"one").unwrap();
    let reopened = DirectoryCheckReceipts::new(path.clone());
    assert_eq!(reopened.find("fmt").unwrap().as_deref(), Some(&b"one"[..]));
    reopened.save("fmt", b"two").unwrap();
    assert_eq!(reopened.find("fmt").unwrap().as_deref(), Some(&b"two"[..]));
    assert_eq!(reopened.find("lint").unwrap(), None);
    let names: Vec<_> = std::fs::read_dir(&path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["fmt.json"]);
}

#[test]
fn a_failed_save_leaves_no_temporary_file() {
    let directory = tempfile::tempdir().unwrap();
    // A directory where the receipt belongs makes the rename fail.
    std::fs::create_dir(directory.path().join("fmt.json")).unwrap();
    let store = DirectoryCheckReceipts::new(directory.path().to_owned());
    store
        .save("fmt", b"one")
        .expect_err("a file does not replace a directory");
    let names: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["fmt.json"]);
}
