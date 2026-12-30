use super::*;
use futures_executor::block_on;

#[test]
fn wrapper_must_be_one_the_style_emits() {
    let wrapper = |script: &str| {
        Command::new("bash")
            .arg("-c")
            .arg(script)
            .arg("bash")
            .arg("cat app.conf")
    };
    for supported in [
        r#"exec 2>&1; exec bash -lc "$1""#,
        r#"unset FREEHAND_SESSION; exec 2>&1; exec bash -lc "$1""#,
        r#"exec 2>&1; exec "$BASH" -c "$1""#,
    ] {
        assert_eq!(script(&wrapper(supported)).unwrap(), "cat app.conf");
    }
    assert!(script(&wrapper("echo ignored")).is_err());
}

#[test]
fn refuses_another_directory_and_records_the_failure() {
    let shell = Shell::new(MemoryFileSystem::new(), "/work", true);
    let command = Command::new("bash")
        .current_dir("/elsewhere")
        .arg("-c")
        .arg("cat file");
    assert!(block_on(shell.run(command)).is_err());
    let capture = &shell.captures()[0];
    assert!(
        capture["error"]
            .as_str()
            .unwrap()
            .contains("workspace root")
    );
    assert_eq!(capture["operations"], json!([]));
    assert_eq!(capture["writes"], json!([]));
}

#[test]
fn refuses_mutations_and_escaping_names_before_calling_the_utility() {
    use crate::trogon::trial::utility::Substitution;
    let files = MemoryFileSystem::new()
        .with_file("/work/app.conf", "before")
        .with_file("/outside", "private")
        .with_link("/work/link", "/outside");
    let shell = Shell::new(files.clone(), "/work", false);
    let mut capture = Capture::default();
    let edit = Step {
        connector: Connector::Always,
        file: Some("app.conf".into()),
        action: Operation::Substitute(vec![Substitution {
            source: "before".into(),
            replacement: "after".into(),
        }]),
    };
    let err = block_on(shell.execute_step(edit, None, &mut capture)).unwrap_err();
    assert!(err.to_string().contains("mutation denied"));
    for name in ["../outside", "/outside", "link"] {
        let read = Step {
            connector: Connector::Always,
            file: Some(name.into()),
            action: Operation::Cat,
        };
        assert!(block_on(shell.execute_step(read, None, &mut capture)).is_err());
    }
    assert!(capture.operations.is_empty());
    assert!(capture.stdout.is_empty());
    assert!(capture.writes.is_empty());
    assert_eq!(
        block_on(files.read_to_string("/work/app.conf".as_ref())).unwrap(),
        "before"
    );
}
