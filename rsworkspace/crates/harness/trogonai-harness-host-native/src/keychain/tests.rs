use std::collections::HashMap;
use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_host::{MapEnvironment, ProcessError, ProcessOutput};

use super::*;

const KEY: &str = Profile::API_KEY_FILE;
const ACCOUNT: &str = "ada";
const SECRET: &str = "vca_secret_value";
const NOT_FOUND_STDERR: &str =
    "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.";

/// What a scripted child answers with.
#[derive(Debug, Clone)]
struct Reply {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Reply {
    fn wrote(stdout: &str) -> Self {
        Self {
            status: ExitStatus::Code(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    fn wrote_bytes(stdout: Vec<u8>) -> Self {
        Self {
            status: ExitStatus::Code(0),
            stdout,
            stderr: Vec::new(),
        }
    }

    fn refused(code: i32, stderr: &str) -> Self {
        Self {
            status: ExitStatus::Code(code),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }
}

/// A spawner that answers known command lines and remembers every call.
#[derive(Default)]
struct Scripted {
    replies: HashMap<String, Reply>,
    seen: Mutex<Vec<Command>>,
}

impl Scripted {
    fn new() -> Self {
        Self::default()
    }

    fn answering(mut self, route: &str, reply: Reply) -> Self {
        self.replies.insert(route.to_owned(), reply);
        self
    }

    fn knowing_the_account(self) -> Self {
        self.answering("/usr/bin/id -un", Reply::wrote("ada\n"))
    }

    fn calls(&self) -> Vec<Command> {
        self.seen.lock().expect("no test panics holding this").clone()
    }
}

/// Which scripted answer a command asks for.
///
/// The framework script takes its operation as an argument rather than as a
/// program of its own, so a load, a store and a delete all share a program
/// and differ at one position.
fn route(command: &Command) -> String {
    if command.program == OSASCRIPT_PROGRAM {
        return format!("osascript {}", command.args.get(4).map_or("", String::as_str));
    }
    format!(
        "{} {}",
        command.program,
        command.args.first().map_or("", String::as_str)
    )
}

#[async_trait]
impl ProcessSpawn for Scripted {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        let asked = route(&command);
        self.seen
            .lock()
            .expect("no test panics holding this")
            .push(command.clone());
        match self.replies.get(&asked) {
            Some(reply) => Ok(ProcessOutput {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: reply.status,
                stdout: reply.stdout.clone(),
                stderr: reply.stderr.clone(),
            }),
            None => Err(ProcessError::NotFound(command.program)),
        }
    }
}

fn named() -> MapEnvironment {
    MapEnvironment::new().with(ACCOUNT_VARIABLE, ACCOUNT)
}

fn keychain(spawn: &Arc<Scripted>, env: MapEnvironment) -> Keychain {
    Keychain::new(spawn.clone(), Arc::new(env), Tracer::disabled())
}

#[test]
fn the_named_account_is_the_one_the_environment_names() {
    let spawn = Arc::new(Scripted::new().knowing_the_account());
    let account = block_on(keychain(&spawn, named().with(ACCOUNT_VARIABLE, "grace")).account());

    assert_eq!(account.expect("named").as_str(), "grace");
    assert!(spawn.calls().is_empty(), "the machine was never asked");
}

#[test]
fn an_environment_that_names_nobody_asks_the_machine() {
    let spawn = Arc::new(Scripted::new().knowing_the_account());
    let account = block_on(keychain(&spawn, MapEnvironment::new()).account());

    assert_eq!(account.expect("resolved").as_str(), ACCOUNT);
}

#[test]
fn a_blank_account_name_is_no_name_at_all() {
    let spawn = Arc::new(Scripted::new().knowing_the_account());
    let account = block_on(keychain(&spawn, MapEnvironment::new().with(ACCOUNT_VARIABLE, "")).account());

    assert_eq!(account.expect("resolved").as_str(), ACCOUNT);
}

#[test]
fn an_account_nothing_can_name_is_refused() {
    let spawn = Arc::new(Scripted::new());
    let account = block_on(keychain(&spawn, MapEnvironment::new()).account());

    assert_eq!(account, Err(KeychainError::AccountUnknown));
}

#[test]
fn an_account_name_is_bounded_where_it_is_made() {
    assert_eq!(
        AccountName::new(&"a".repeat(MAX_ACCOUNT_BYTES + 1)),
        Err(KeychainError::AccountUnknown)
    );
    assert!(AccountName::new(&"a".repeat(MAX_ACCOUNT_BYTES)).is_ok());
}

#[test]
fn a_stored_key_comes_back_without_the_line_endings_around_it() {
    let spawn =
        Arc::new(Scripted::new().answering("/usr/bin/security find-generic-password", Reply::wrote("vca_stored\n")));
    let found = block_on(keychain(&spawn, named()).load(KEY));

    assert_eq!(found, Ok(Some("vca_stored".to_owned())));
}

#[test]
fn nothing_stored_is_absence_rather_than_failure() {
    let spawn = Arc::new(Scripted::new().answering(
        "/usr/bin/security find-generic-password",
        Reply::refused(44, NOT_FOUND_STDERR),
    ));
    let found = block_on(keychain(&spawn, named()).load(KEY));

    assert_eq!(found, Ok(None));
}

#[test]
fn a_read_that_failed_for_another_reason_is_not_absence() {
    let spawn = Arc::new(Scripted::new().answering(
        "/usr/bin/security find-generic-password",
        Reply::refused(1, "security: User interaction is not allowed."),
    ));
    let found = block_on(keychain(&spawn, named()).load(KEY));

    assert_eq!(found, Err(SecretError::Unreadable));
}

#[test]
fn an_item_holding_nothing_holds_no_credential() {
    let spawn = Arc::new(Scripted::new().answering("/usr/bin/security find-generic-password", Reply::wrote("\n")));
    let found = block_on(keychain(&spawn, named()).load(KEY));

    assert_eq!(found, Ok(None));
}

#[test]
fn a_credential_this_store_does_not_hold_is_refused() {
    let spawn = Arc::new(Scripted::new());

    assert_eq!(
        block_on(keychain(&spawn, named()).load("something-else")),
        Err(SecretError::Unreadable)
    );
    assert!(spawn.calls().is_empty(), "nothing was looked up");
}

#[test]
fn the_secret_reaches_the_bridge_on_stdin_and_never_in_an_argument() {
    let spawn = Arc::new(Scripted::new().answering("/usr/bin/expect -c", Reply::wrote("")));
    block_on(keychain(&spawn, named()).store(KEY, SECRET)).expect("stored");

    let calls = spawn.calls();
    let asked = calls.first().expect("the bridge ran");
    assert_eq!(asked.program, EXPECT_PROGRAM);
    assert!(asked.args[1].contains("set timeout 10"), "the bridge is bounded");
    for argument in &asked.args {
        assert_ne!(argument, SECRET, "no argument carries the secret");
    }

    let expected = format!(
        "{}\n{}\n{}\n{ACCOUNT}{SERVICE_NAME}{SECRET}",
        ACCOUNT.len(),
        SERVICE_NAME.len(),
        SECRET.len()
    );
    assert_eq!(asked.stdin.as_deref(), Some(expected.as_bytes()));
}

#[test]
fn an_empty_value_is_not_a_credential() {
    let spawn = Arc::new(Scripted::new());
    let stored = block_on(keychain(&spawn, named()).store(KEY, ""));

    assert!(matches!(stored, Err(SecretError::WriteFailed(_))));
    assert!(spawn.calls().is_empty(), "nothing was spawned");
}

#[test]
fn a_bridge_that_ended_badly_is_a_failed_write() {
    let spawn = Arc::new(Scripted::new().answering("/usr/bin/expect -c", Reply::refused(124, "")));
    let stored = block_on(keychain(&spawn, named()).store(KEY, SECRET));

    assert!(matches!(stored, Err(SecretError::WriteFailed(_))));
}

#[test]
fn removing_reports_whether_there_was_anything_to_remove() {
    let present = Arc::new(Scripted::new().answering("/usr/bin/security delete-generic-password", Reply::wrote("")));
    assert_eq!(
        block_on(keychain(&present, named()).remove_service(SERVICE_NAME)),
        Ok(true)
    );

    let absent = Arc::new(Scripted::new().answering(
        "/usr/bin/security delete-generic-password",
        Reply::refused(44, NOT_FOUND_STDERR),
    ));
    assert_eq!(
        block_on(keychain(&absent, named()).remove_service(SERVICE_NAME)),
        Ok(false)
    );
}

#[test]
fn a_removal_that_failed_is_not_an_absence() {
    let spawn = Arc::new(Scripted::new().answering(
        "/usr/bin/security delete-generic-password",
        Reply::refused(1, "security: User interaction is not allowed."),
    ));
    let removed = block_on(keychain(&spawn, named()).remove_service(SERVICE_NAME));

    assert!(matches!(removed, Err(KeychainError::DeleteFailed(_))));
}

#[test]
fn the_interactive_prompt_asks_macos_for_the_value_and_names_no_secret() {
    let spawn = Arc::new(Scripted::new());
    let asked = block_on(keychain(&spawn, named()).interactive_store_command()).expect("built");

    assert_eq!(asked.program, SECURITY_PROGRAM);
    assert_eq!(asked.args.last().map(String::as_str), Some("-w"));
    assert!(asked.stdin.is_none(), "the value is typed, not fed");
}

#[test]
fn a_host_with_no_terminal_to_lend_leaves_the_prompt_to_its_caller() {
    let spawn = Arc::new(Scripted::new());
    let prompted = block_on(keychain(&spawn, named()).store_interactive(KEY));

    assert_eq!(prompted, Ok(false));
}

#[test]
fn the_framework_script_is_addressed_at_one_account_and_one_service() {
    let spawn = Arc::new(Scripted::new().answering("osascript load", Reply::wrote(r#"{"servers":{}}"#)));
    let found = block_on(keychain(&spawn, named()).load_mcp_credentials()).expect("read");

    assert_eq!(found.expect("stored").expose(), r#"{"servers":{}}"#);
    let calls = spawn.calls();
    let asked = calls.first().expect("the script ran");
    assert_eq!(asked.program, OSASCRIPT_PROGRAM);
    assert!(asked.args[3].contains("SecItemCopyMatching"));
    assert_eq!(asked.args[4], "load");
    assert_eq!(asked.args[5], ACCOUNT);
    assert_eq!(asked.args[6], MCP_CREDENTIALS_SERVICE_NAME);
    assert_eq!(asked.timeout, Some(KEYCHAIN_TIMEOUT));
}

#[test]
fn an_mcp_store_that_is_not_there_is_told_apart_from_one_that_failed() {
    let missing = Arc::new(Scripted::new().answering("osascript load", Reply::wrote("")));
    assert_eq!(
        block_on(keychain(&missing, named()).load_mcp_credentials()),
        Err(KeychainError::ItemNotFound)
    );

    let broken = Arc::new(Scripted::new().answering("osascript load", Reply::refused(1, "keychain status=-25293")));
    assert!(matches!(
        block_on(keychain(&broken, named()).load_mcp_credentials()),
        Err(KeychainError::ReadFailed(_))
    ));
}

#[test]
fn an_mcp_store_larger_than_the_bound_is_refused_rather_than_kept() {
    let oversize = vec![b'x'; MAX_MCP_CREDENTIALS_BYTES + 1];
    let spawn = Arc::new(Scripted::new().answering("osascript load", Reply::wrote_bytes(oversize.clone())));
    assert!(matches!(
        block_on(keychain(&spawn, named()).load_mcp_credentials()),
        Err(KeychainError::ReadFailed(_))
    ));

    let writing = Arc::new(Scripted::new());
    assert!(matches!(
        block_on(keychain(&writing, named()).store_mcp_credentials(&oversize)),
        Err(KeychainError::WriteFailed(_))
    ));
    assert!(writing.calls().is_empty(), "nothing was spawned");
}

#[test]
fn the_mcp_store_travels_on_stdin_rather_than_in_an_argument() {
    let value = br#"{"servers":{"a":{"token":"vca_stored_token"}}}"#;
    let spawn = Arc::new(Scripted::new().answering("osascript store", Reply::wrote("")));
    block_on(keychain(&spawn, named()).store_mcp_credentials(value)).expect("stored");

    let calls = spawn.calls();
    let asked = calls.first().expect("the script ran");
    assert_eq!(asked.args[4], "store");
    assert_eq!(asked.stdin.as_deref(), Some(value.as_slice()));
    for argument in &asked.args {
        assert!(!argument.contains("vca_stored_token"), "no argument carries the store");
    }
}

#[test]
fn the_mcp_deletion_answers_with_the_markers_its_script_defines() {
    let removed = Arc::new(Scripted::new().answering("osascript delete", Reply::wrote("1")));
    assert_eq!(block_on(keychain(&removed, named()).delete_mcp_credentials()), Ok(true));

    let absent = Arc::new(Scripted::new().answering("osascript delete", Reply::wrote("0\n")));
    assert_eq!(block_on(keychain(&absent, named()).delete_mcp_credentials()), Ok(false));

    let confused = Arc::new(Scripted::new().answering("osascript delete", Reply::wrote("")));
    assert!(matches!(
        block_on(keychain(&confused, named()).delete_mcp_credentials()),
        Err(KeychainError::DeleteFailed(_))
    ));
}

#[test]
fn turning_stored_credentials_off_is_honoured_by_this_backend_too() {
    let spawn = Arc::new(Scripted::new());

    assert!(!keychain(&spawn, named()).is_disabled());
    assert!(keychain(&spawn, named().with(DISABLE_VARIABLE, "1")).is_disabled());
    assert!(keychain(&spawn, named().with(DISABLE_VARIABLE, "TRUE")).is_disabled());
    assert!(!keychain(&spawn, named().with(DISABLE_VARIABLE, "no")).is_disabled());
}

#[test]
fn this_backend_is_offered_only_where_there_is_a_keychain() {
    assert_eq!(available(), cfg!(target_os = "macos"));
}

#[test]
#[cfg(target_os = "macos")]
fn the_default_keychain_probe_reports_availability_from_its_exit_code() {
    let available = Arc::new(Scripted::new().answering("/usr/bin/security default-keychain", Reply::wrote("")));
    assert!(block_on(keychain(&available, named()).user_default_keychain_available()).expect("asked"));

    let unavailable = Arc::new(Scripted::new().answering(
        "/usr/bin/security default-keychain",
        Reply::refused(1, "no default keychain"),
    ));
    assert!(!block_on(keychain(&unavailable, named()).user_default_keychain_available()).expect("asked"));
}

#[test]
#[cfg(not(target_os = "macos"))]
fn the_default_keychain_probe_is_absent_where_there_is_no_keychain() {
    let spawn = Arc::new(Scripted::new());
    assert!(!block_on(keychain(&spawn, named()).user_default_keychain_available()).expect("asked"));
    assert!(spawn.calls().is_empty(), "the machine was never asked");
}

#[test]
#[cfg(target_os = "macos")]
fn presence_is_reported_without_reading_a_secret() {
    let present = Arc::new(Scripted::new().answering("osascript presence", Reply::wrote("present")));
    assert_eq!(
        block_on(keychain(&present, named()).contains()),
        Ok(SecretStorePresence::Present)
    );

    let missing = Arc::new(Scripted::new().answering("osascript presence", Reply::wrote("missing")));
    assert_eq!(
        block_on(keychain(&missing, named()).oauth_session_presence()),
        Ok(SecretStorePresence::Missing)
    );
}

#[test]
#[cfg(not(target_os = "macos"))]
fn presence_is_missing_where_there_is_no_keychain() {
    let spawn = Arc::new(Scripted::new());
    assert_eq!(
        block_on(keychain(&spawn, named()).contains()),
        Ok(SecretStorePresence::Missing)
    );
    assert!(spawn.calls().is_empty(), "the machine was never asked");
}

#[test]
fn an_oauth_session_is_bounded_and_reached_through_the_framework_script() {
    let value = br#"{"issuer":"https://issuer.example","tokens":{}}"#;
    let spawn = Arc::new(Scripted::new().answering("osascript load", Reply::wrote_bytes(value.to_vec())));
    let found = block_on(keychain(&spawn, named()).load_oauth_session()).expect("read");
    assert_eq!(
        found.expect("stored").expose(),
        std::str::from_utf8(value).expect("utf8")
    );

    let calls = spawn.calls();
    let asked = calls.first().expect("the script ran");
    assert_eq!(asked.args[6], OAUTH_SESSION_SERVICE_NAME);

    let oversize = vec![b'x'; MAX_OAUTH_SESSION_BYTES + 1];
    let writing = Arc::new(Scripted::new());
    assert!(matches!(
        block_on(keychain(&writing, named()).store_oauth_session(&oversize)),
        Err(KeychainError::WriteFailed(_))
    ));
}

#[test]
fn an_oauth_session_deletion_answers_with_the_same_markers_as_mcp() {
    let removed = Arc::new(Scripted::new().answering("osascript delete", Reply::wrote("1")));
    assert_eq!(block_on(keychain(&removed, named()).delete_oauth_session()), Ok(true));
}
