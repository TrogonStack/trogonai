//! Claims about `run_check`, held against the built `check-tool` component.
//!
//! Each test declares one check whose program is a script outside the
//! workspace. The script appends a line to a log every time it runs, so a test
//! tells a reused result from a fresh run by counting lines, and it fails when
//! its input contains `bad`, so a test can make a check fail on demand.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::CancelToken;
use trogonai_harness_host_native::ProcessEnvironment;
use trogonai_harness_tool_roles::check_service::{
    CheckAdmission, CheckCatalog, CheckReceiptStore, DeclaredCheck, DirectoryCheckReceipts, MemoryCheckReceipts,
};
use trogonai_harness_tool_roles::native_tool_roles::{NativeToolRoles, RoleCallError, RoleCallRequest};
use trogonai_harness_tool_roles::process_service::{HostEnvironment, ProcessAdmission, ProcessLimits};
use trogonai_harness_tool_roles::tool_types::trogonstack::trogonai_tool::types::{CallError, Outcome};
use trogonai_harness_tool_roles::{HostToolCallContext, ToolComponentPath};

/// The built component: from the directory set at compile time, as the file
/// tools' claims find theirs, or this workspace's `target/components`.
///
/// # Panics
///
/// When it is not built: a claim nothing checked must not pass.
fn artifact() -> PathBuf {
    let directory = option_env!("TROGONAI_HARNESS_COMPONENTS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components"),
        PathBuf::from,
    );
    let path = directory.join("trogonai-check-tool.wasm");
    assert!(
        path.is_file(),
        "{} is not built; run mise run harness:components",
        path.display()
    );
    path
}

struct Fixture {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    program: PathBuf,
    log: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp root");
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&workspace).expect("workspace");
        std::fs::write(workspace.join("input.txt"), "good\n").expect("input");
        std::fs::write(workspace.join("config.toml"), "width = 100\n").expect("config");
        let log = root.path().join("runs.log");
        let program = root.path().join("checker.sh");
        let fixture = Self {
            _root: root,
            workspace,
            program,
            log,
        };
        fixture.write_program("");
        fixture
    }

    fn write_program(&self, extra: &str) {
        let script = format!(
            "#!/bin/sh\necho run >> '{}'\n{extra}if grep -q bad \"$1\"; then echo \"$1 is bad\"; exit 1; fi\necho \"$1 is good\"\n",
            self.log.display()
        );
        std::fs::write(&self.program, script).expect("program");
        #[cfg(unix)]
        std::fs::set_permissions(&self.program, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("executable");
    }

    fn runs(&self) -> usize {
        std::fs::read_to_string(&self.log)
            .map(|log| log.lines().count())
            .unwrap_or(0)
    }

    fn check(&self) -> DeclaredCheck {
        DeclaredCheck {
            name: "format".to_owned(),
            description: "Checks input.txt.".to_owned(),
            program: self.program.clone(),
            args: vec!["input.txt".to_owned()],
            inputs: vec!["input.txt".to_owned(), "config.toml".to_owned()],
            timeout: Duration::from_secs(20),
        }
    }

    async fn roles(&self, check: DeclaredCheck, receipts: Arc<dyn CheckReceiptStore>) -> NativeToolRoles {
        let admission = ProcessAdmission {
            environment: HostEnvironment::from_environment(&ProcessEnvironment),
            limits: ProcessLimits::default(),
        };
        NativeToolRoles::load_with_process(
            &[ToolComponentPath::new(artifact()).expect("path")],
            Some(&self.workspace),
            Some(&admission),
        )
        .await
        .expect("the check component is admitted")
        .with_checks(CheckAdmission {
            catalog: Arc::new(CheckCatalog::new(vec![check]).expect("a valid declaration")),
            receipts,
        })
    }
}

async fn run(roles: &NativeToolRoles, input_json: &str) -> Result<Outcome, RoleCallError> {
    run_until(roles, input_json, CancelToken::new()).await
}

async fn run_until(roles: &NativeToolRoles, input_json: &str, cancel: CancelToken) -> Result<Outcome, RoleCallError> {
    roles
        .call(
            RoleCallRequest {
                session_id: "session".to_owned(),
                turn_id: 1,
                id: "call".to_owned(),
                name: "run_check".to_owned(),
                input_json: input_json.to_owned(),
                input_byte_length: u64::try_from(input_json.len()).expect("length"),
                approved_read: None,
                home: None,
                read_judge: None,
            },
            HostToolCallContext {
                cancel,
                deadline: Some(Duration::from_secs(30)),
                max_result_bytes: 64 * 1024,
            },
        )
        .await
}

async fn format(roles: &NativeToolRoles) -> Outcome {
    run(roles, r#"{"name":"format"}"#).await.expect("the check answers")
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn an_unchanged_pass_is_reused_without_running_the_check_again() {
    let fixture = Fixture::new();
    let roles = fixture
        .roles(fixture.check(), Arc::new(MemoryCheckReceipts::default()))
        .await;

    let first = format(&roles).await;
    assert!(
        first.content.starts_with("Check `format` passed (exit code 0)."),
        "{}",
        first.content
    );
    assert!(first.content.contains("Recorded:"), "{}", first.content);
    assert!(first.content.contains("input.txt is good"), "{}", first.content);
    assert_eq!(fixture.runs(), 1);

    let second = format(&roles).await;
    assert!(second.content.contains("Reused:"), "{}", second.content);
    assert!(second.content.contains("input.txt is good"), "{}", second.content);
    assert!(!second.is_error);
    assert_eq!(fixture.runs(), 1, "a reused pass must not run the check");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn any_change_to_an_input_the_program_or_the_declaration_runs_the_check_again() {
    let fixture = Fixture::new();
    let receipts: Arc<dyn CheckReceiptStore> = Arc::new(MemoryCheckReceipts::default());
    let roles = fixture.roles(fixture.check(), Arc::clone(&receipts)).await;
    format(&roles).await;
    assert_eq!(fixture.runs(), 1);

    // The same size and the same modification second are no help to a stale pass.
    std::fs::write(fixture.workspace.join("config.toml"), "width = 35 \n").expect("config");
    let after_config = format(&roles).await;
    assert!(after_config.content.contains("Recorded:"), "{}", after_config.content);
    assert_eq!(fixture.runs(), 2, "a config edit runs the check");

    fixture.write_program("# a new formatter build\n");
    format(&roles).await;
    assert_eq!(fixture.runs(), 3, "new program bytes run the check");

    let mut declared = fixture.check();
    declared.args.push("--strict".to_owned());
    let redeclared = fixture.roles(declared, Arc::clone(&receipts)).await;
    format(&redeclared).await;
    assert_eq!(fixture.runs(), 4, "changed arguments run the check");

    // An unrelated file is not an input.
    std::fs::write(fixture.workspace.join("notes.txt"), "edited\n").expect("notes");
    let unrelated = format(&redeclared).await;
    assert!(unrelated.content.contains("Reused:"), "{}", unrelated.content);
    assert_eq!(fixture.runs(), 4);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn a_failure_is_reported_and_never_reused() {
    let fixture = Fixture::new();
    std::fs::write(fixture.workspace.join("input.txt"), "bad\n").expect("input");
    let roles = fixture
        .roles(fixture.check(), Arc::new(MemoryCheckReceipts::default()))
        .await;
    for expected_runs in [1, 2] {
        let outcome = format(&roles).await;
        assert!(
            outcome.content.starts_with("Check `format` failed (exit code 1)."),
            "{}",
            outcome.content
        );
        assert!(!outcome.content.contains("Reused:"), "{}", outcome.content);
        assert!(!outcome.content.contains("Recorded:"), "{}", outcome.content);
        assert_eq!(fixture.runs(), expected_runs);
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn a_missing_program_is_reported_unknown_even_with_a_matching_receipt() {
    let fixture = Fixture::new();
    let receipts: Arc<dyn CheckReceiptStore> = Arc::new(MemoryCheckReceipts::default());
    let roles = fixture.roles(fixture.check(), Arc::clone(&receipts)).await;
    format(&roles).await;
    std::fs::remove_file(&fixture.program).expect("remove program");

    let outcome = format(&roles).await;
    assert!(outcome.is_error);
    assert!(outcome.content.contains("could not run"), "{}", outcome.content);
    assert!(outcome.content.contains("unknown"), "{}", outcome.content);
    assert_eq!(fixture.runs(), 1);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn a_missing_input_runs_the_check_but_records_nothing() {
    let fixture = Fixture::new();
    std::fs::remove_file(fixture.workspace.join("config.toml")).expect("remove config");
    let receipts = Arc::new(MemoryCheckReceipts::default());
    let roles = fixture
        .roles(fixture.check(), Arc::clone(&receipts) as Arc<dyn CheckReceiptStore>)
        .await;
    for expected_runs in [1, 2] {
        let outcome = format(&roles).await;
        assert!(
            outcome
                .content
                .contains("Not recorded for reuse: input `config.toml` is missing."),
            "{}",
            outcome.content
        );
        assert_eq!(fixture.runs(), expected_runs);
    }
    assert_eq!(receipts.find("format").expect("readable"), None);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn an_input_that_is_not_a_readable_file_is_named_with_the_reason() {
    let fixture = Fixture::new();
    std::fs::create_dir(fixture.workspace.join("directory")).expect("directory");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&fixture.workspace, fixture.workspace.join("link")).expect("link");
    for (input, reason) in [
        ("directory", "input `directory` is not a file."),
        #[cfg(unix)]
        (
            "link/input.txt",
            "input `link/input.txt` could not be read: escaped-root.",
        ),
    ] {
        let mut declared = fixture.check();
        declared.inputs.push(input.to_owned());
        let receipts = Arc::new(MemoryCheckReceipts::default());
        let roles = fixture
            .roles(declared, Arc::clone(&receipts) as Arc<dyn CheckReceiptStore>)
            .await;
        let outcome = format(&roles).await;
        assert!(
            outcome.content.contains(&format!("Not recorded for reuse: {reason}")),
            "{}",
            outcome.content
        );
        assert_eq!(receipts.find("format").expect("readable"), None);
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn an_input_edited_and_restored_while_the_check_ran_records_nothing() {
    // Restored in place, and by a replacement that keeps the old write time.
    for edit in [
        "sleep 0.1\necho edited > input.txt\necho good > input.txt\n",
        "cp -p input.txt restored\nmv restored input.txt\n",
    ] {
        let fixture = Fixture::new();
        fixture.write_program(edit);
        let receipts = Arc::new(MemoryCheckReceipts::default());
        let roles = fixture
            .roles(fixture.check(), Arc::clone(&receipts) as Arc<dyn CheckReceiptStore>)
            .await;
        let outcome = format(&roles).await;
        assert!(
            outcome.content.contains("an input changed while the check ran"),
            "{}",
            outcome.content
        );
        assert_eq!(receipts.find("format").expect("readable"), None);
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn a_cancelled_check_answers_cancelled_not_the_signal_that_stopped_it() {
    let fixture = Fixture::new();
    fixture.write_program("while [ ! -e go ]; do sleep 0.01; done\nkill -KILL $$\n");
    let receipts = Arc::new(MemoryCheckReceipts::default());
    let roles = fixture
        .roles(fixture.check(), Arc::clone(&receipts) as Arc<dyn CheckReceiptStore>)
        .await;
    let cancel = CancelToken::new();
    let stop = async {
        while fixture.runs() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The runtime has this one thread, so blocking it keeps the guest from
        // hearing that the signal ended the check until the call is cancelled.
        std::fs::write(fixture.workspace.join("go"), "").expect("go");
        std::thread::sleep(Duration::from_millis(500));
        cancel.cancel();
    };
    let (outcome, ()) = tokio::join!(run_until(&roles, r#"{"name":"format"}"#, cancel.clone()), stop);
    match outcome {
        Err(RoleCallError::Role(error)) => assert!(matches!(*error, CallError::Cancelled), "{error:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(receipts.find("format").expect("readable"), None);
}

/// Cancels the call while it looks for a receipt, the last step before a check
/// is reused or started.
struct CancellingReceipts {
    receipts: Arc<dyn CheckReceiptStore>,
    cancel: CancelToken,
}

impl CheckReceiptStore for CancellingReceipts {
    fn find(&self, check: &str) -> std::io::Result<Option<Vec<u8>>> {
        let found = self.receipts.find(check);
        self.cancel.cancel();
        found
    }

    fn save(&self, check: &str, receipt: &[u8]) -> std::io::Result<()> {
        self.receipts.save(check, receipt)
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn a_call_cancelled_before_the_check_starts_neither_runs_nor_reuses_it() {
    let fixture = Fixture::new();
    let receipts: Arc<dyn CheckReceiptStore> = Arc::new(MemoryCheckReceipts::default());
    // The first pass finds no receipt to reuse, the second finds a matching one.
    for recorded_runs in [0, 1] {
        let cancel = CancelToken::new();
        let roles = fixture
            .roles(
                fixture.check(),
                Arc::new(CancellingReceipts {
                    receipts: Arc::clone(&receipts),
                    cancel: cancel.clone(),
                }),
            )
            .await;
        match run_until(&roles, r#"{"name":"format"}"#, cancel).await {
            Err(RoleCallError::Role(error)) => assert!(matches!(*error, CallError::Cancelled), "{error:?}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(fixture.runs(), recorded_runs, "a cancelled call must not run the check");

        let roles = fixture.roles(fixture.check(), Arc::clone(&receipts)).await;
        format(&roles).await;
        assert_eq!(fixture.runs(), 1);
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn a_receipt_on_disk_is_reused_by_a_new_host_and_a_damaged_one_is_not() {
    let fixture = Fixture::new();
    let directory = fixture._root.path().join("receipts");
    let first = fixture
        .roles(
            fixture.check(),
            Arc::new(DirectoryCheckReceipts::new(directory.clone())),
        )
        .await;
    format(&first).await;
    drop(first);

    let reopened = fixture
        .roles(
            fixture.check(),
            Arc::new(DirectoryCheckReceipts::new(directory.clone())),
        )
        .await;
    let outcome = format(&reopened).await;
    assert!(outcome.content.contains("Reused:"), "{}", outcome.content);
    assert_eq!(fixture.runs(), 1);

    std::fs::write(directory.join("format.json"), b"{\"version\":1").expect("damage");
    let outcome = format(&reopened).await;
    assert!(outcome.content.contains("Recorded:"), "{}", outcome.content);
    assert_eq!(fixture.runs(), 2, "a damaged receipt costs one run, never a pass");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn a_name_that_is_not_declared_is_refused_with_the_declared_names() {
    let fixture = Fixture::new();
    let roles = fixture
        .roles(fixture.check(), Arc::new(MemoryCheckReceipts::default()))
        .await;
    for input in [r#"{"name":"lint"}"#, r#"{}"#] {
        match run(&roles, input).await {
            Err(RoleCallError::Role(error)) => match *error {
                CallError::InvalidArguments(reason) => {
                    assert!(reason.contains("`format`"), "{reason}");
                }
                other => panic!("{input}: {other:?}"),
            },
            other => panic!("{input}: {other:?}"),
        }
    }
    assert_eq!(fixture.runs(), 0);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-check-tool.wasm")]
#[tokio::test]
async fn a_check_role_without_declared_checks_is_unavailable() {
    let path = artifact();
    let fixture = Fixture::new();
    let admission = ProcessAdmission {
        environment: HostEnvironment::from_environment(&ProcessEnvironment),
        limits: ProcessLimits::default(),
    };
    let roles = NativeToolRoles::load_with_process(
        &[ToolComponentPath::new(path).expect("path")],
        Some(&fixture.workspace),
        Some(&admission),
    )
    .await
    .expect("admitted");
    assert!(matches!(
        run(&roles, r#"{"name":"format"}"#).await,
        Err(RoleCallError::Unavailable)
    ));
    let refused = NativeToolRoles::load_with_process(
        &[ToolComponentPath::new(artifact()).expect("path")],
        Some(&fixture.workspace),
        None,
    )
    .await
    .expect_err("a check role runs processes");
    assert!(refused.to_string().contains("--admit-process"), "{refused}");
}
