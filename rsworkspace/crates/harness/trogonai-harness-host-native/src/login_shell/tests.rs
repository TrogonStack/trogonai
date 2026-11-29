use super::{DIRECTORY_PROGRAM, GETENT_PROGRAM, ID_PROGRAM, LoginShellLookup, PasswordDatabase};
use async_trait::async_trait;
use futures_executor::block_on;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use trogonai_harness_host::{Command, ExitStatus, ProcessError, ProcessOutput, ProcessSpawn};

/// The uid every scripted machine here reports.
const UID: &str = "501";

/// A record as Directory Service prints it.
const DIRECTORY_RECORD: &str =
    "name: ada\npassword: ********\nuid: 501\ngid: 20\ndir: /home/ada\nshell: /bin/zsh\ngecos: Ada\n";

/// A record as the name service switch prints it.
const PASSWD_RECORD: &str = "ada:x:501:501:Ada:/home/ada:/usr/bin/fish\n";

struct Scripted {
    replies: BTreeMap<String, ProcessOutput>,
    seen: Mutex<Vec<Command>>,
}

impl Scripted {
    fn new() -> Self {
        Self {
            replies: BTreeMap::new(),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn knowing_the_identity(self) -> Self {
        self.answering(ID_PROGRAM, succeeded(UID))
    }

    fn answering(mut self, program: &str, reply: ProcessOutput) -> Self {
        self.replies.insert(program.to_owned(), reply);
        self
    }

    fn calls(&self) -> Vec<Command> {
        self.seen.lock().expect("no test panics holding this").clone()
    }
}

#[async_trait]
impl ProcessSpawn for Scripted {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.seen
            .lock()
            .expect("no test panics holding this")
            .push(command.clone());
        match self.replies.get(&command.program) {
            Some(reply) => Ok(reply.clone()),
            None => Err(ProcessError::NotFound(command.program)),
        }
    }
}

fn succeeded(stdout: &str) -> ProcessOutput {
    ProcessOutput {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

fn refused() -> ProcessOutput {
    ProcessOutput {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: ExitStatus::Code(1),
        stdout: Vec::new(),
        stderr: b"no such user\n".to_vec(),
    }
}

fn lookup(spawn: &Arc<Scripted>, database: PasswordDatabase) -> LoginShellLookup {
    LoginShellLookup {
        spawn: spawn.clone(),
        database,
    }
}

fn answer(spawn: &Arc<Scripted>, database: PasswordDatabase) -> Option<PathBuf> {
    block_on(lookup(spawn, database).configured())
}

#[test]
fn the_shell_directory_service_records_is_the_one_trogonai_uses() {
    let spawn = Arc::new(
        Scripted::new()
            .knowing_the_identity()
            .answering(DIRECTORY_PROGRAM, succeeded(DIRECTORY_RECORD)),
    );

    assert_eq!(
        answer(&spawn, PasswordDatabase::DirectoryService),
        Some(PathBuf::from("/bin/zsh"))
    );
}

#[test]
fn the_shell_the_name_service_switch_records_is_the_one_trogonai_uses() {
    let spawn = Arc::new(
        Scripted::new()
            .knowing_the_identity()
            .answering(GETENT_PROGRAM, succeeded(PASSWD_RECORD)),
    );

    assert_eq!(
        answer(&spawn, PasswordDatabase::NameServiceSwitch),
        Some(PathBuf::from("/usr/bin/fish"))
    );
}

#[test]
fn the_record_asked_for_is_the_one_belonging_to_this_process() {
    let spawn = Arc::new(
        Scripted::new()
            .knowing_the_identity()
            .answering(DIRECTORY_PROGRAM, succeeded(DIRECTORY_RECORD)),
    );
    answer(&spawn, PasswordDatabase::DirectoryService);

    let calls = spawn.calls();
    assert_eq!(calls[0].program, ID_PROGRAM);
    assert_eq!(calls[0].args, vec!["-u".to_owned()]);
    assert_eq!(calls[1].program, DIRECTORY_PROGRAM);
    assert!(
        calls[1].args.contains(&"uid".to_owned()) && calls[1].args.contains(&UID.to_owned()),
        "the lookup names the identity rather than a name: {:?}",
        calls[1].args
    );
}

#[test]
fn a_machine_that_cannot_say_who_is_running_is_asked_nothing_further() {
    let spawn = Arc::new(
        Scripted::new()
            .answering(ID_PROGRAM, refused())
            .answering(DIRECTORY_PROGRAM, succeeded(DIRECTORY_RECORD)),
    );

    assert_eq!(answer(&spawn, PasswordDatabase::DirectoryService), None);
    assert_eq!(spawn.calls().len(), 1, "the database was never asked");
}

#[test]
fn an_identity_that_is_not_a_number_never_reaches_a_command_line() {
    let spawn = Arc::new(
        Scripted::new()
            .answering(ID_PROGRAM, succeeded("501; rm -rf /\n"))
            .answering(DIRECTORY_PROGRAM, succeeded(DIRECTORY_RECORD)),
    );

    assert_eq!(answer(&spawn, PasswordDatabase::DirectoryService), None);
    assert_eq!(spawn.calls().len(), 1, "the database was never asked");
}

#[test]
fn a_database_that_refused_the_lookup_is_no_answer() {
    let spawn = Arc::new(
        Scripted::new()
            .knowing_the_identity()
            .answering(DIRECTORY_PROGRAM, refused()),
    );

    assert_eq!(answer(&spawn, PasswordDatabase::DirectoryService), None);
}

#[test]
fn a_record_holding_no_shell_is_no_answer() {
    let spawn = Arc::new(
        Scripted::new()
            .knowing_the_identity()
            .answering(DIRECTORY_PROGRAM, succeeded("name: ada\nuid: 501\n"))
            .answering(GETENT_PROGRAM, succeeded("ada:x:501:501:Ada:/home/ada\n")),
    );

    assert_eq!(answer(&spawn, PasswordDatabase::DirectoryService), None);
    assert_eq!(answer(&spawn, PasswordDatabase::NameServiceSwitch), None);
}

#[test]
fn a_record_holding_an_empty_shell_is_no_answer() {
    let spawn = Arc::new(
        Scripted::new()
            .knowing_the_identity()
            .answering(DIRECTORY_PROGRAM, succeeded("shell: \n"))
            .answering(GETENT_PROGRAM, succeeded("ada:x:501:501:Ada:/home/ada:\n")),
    );

    assert_eq!(answer(&spawn, PasswordDatabase::DirectoryService), None);
    assert_eq!(answer(&spawn, PasswordDatabase::NameServiceSwitch), None);
}

#[test]
fn a_shell_longer_than_a_caller_can_hold_is_no_answer() {
    let long = format!("shell: /{}\n", "s".repeat(4096));
    let spawn = Arc::new(
        Scripted::new()
            .knowing_the_identity()
            .answering(DIRECTORY_PROGRAM, succeeded(&long)),
    );

    assert_eq!(answer(&spawn, PasswordDatabase::DirectoryService), None);
}

#[test]
fn the_program_asked_is_the_one_this_platform_ships() {
    let expected = if cfg!(target_os = "macos") {
        PasswordDatabase::DirectoryService
    } else {
        PasswordDatabase::NameServiceSwitch
    };

    assert_eq!(PasswordDatabase::of_host(), expected);
}
