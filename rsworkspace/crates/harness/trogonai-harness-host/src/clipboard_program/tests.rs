#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Mutex;

use futures_executor::block_on;

use crate::process::{ExitStatus, ProcessError, ProcessOutput};

use super::*;

struct Recording {
    reply: Mutex<Option<Result<ProcessOutput, ProcessError>>>,
    seen: Mutex<Vec<Command>>,
}

impl Recording {
    fn new(reply: Result<ProcessOutput, ProcessError>) -> Arc<Self> {
        Arc::new(Self {
            reply: Mutex::new(Some(reply)),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn ended(status: ExitStatus) -> Result<ProcessOutput, ProcessError> {
        Ok(ProcessOutput {
            completeness: crate::process::OutputCompleteness::Complete,
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }

    fn commands(&self) -> Vec<Command> {
        self.seen.lock().expect("a test lock").clone()
    }

    fn only(&self) -> Command {
        let mut asked = self.commands();
        assert_eq!(asked.len(), 1, "one program is run per copy");
        asked.remove(0)
    }

    fn words(&self) -> Vec<String> {
        self.commands()
            .into_iter()
            .map(|command| {
                let mut words = vec![command.program];
                words.extend(command.args);
                words.join(" ")
            })
            .collect()
    }
}

#[async_trait]
impl ProcessSpawn for Recording {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.seen.lock().expect("a test lock").push(command);
        self.reply
            .lock()
            .expect("a test lock")
            .take()
            .unwrap_or_else(|| Err(ProcessError::SpawnFailed("asked twice".to_owned())))
    }
}

fn clipboard(
    operating_system: OperatingSystem,
    reply: Result<ProcessOutput, ProcessError>,
) -> (ProgramClipboard, Arc<Recording>) {
    let host = Recording::new(reply);
    (ProgramClipboard::new(host.clone(), operating_system), host)
}

fn printed(stdout: &str) -> Result<ProcessOutput, ProcessError> {
    Ok(ProcessOutput {
        completeness: crate::process::OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    })
}

#[test]
fn a_picture_on_the_pasteboard_comes_back_as_the_bytes_of_a_png() {
    let (clipboard, host) = clipboard(OperatingSystem::MacOs, printed("«data PNGf89504E470D0A1A0A»\n"));

    assert_eq!(
        block_on(clipboard.image()),
        Ok(Some(vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A])),
    );
    assert_eq!(host.only().program, "osascript");
}

#[test]
fn a_pasteboard_holding_something_that_is_not_a_picture_holds_no_picture() {
    let (clipboard, _host) = clipboard(OperatingSystem::MacOs, printed("some copied text\n"));

    assert_eq!(block_on(clipboard.image()), Ok(None));
}

#[test]
fn a_pasteboard_the_script_could_not_read_holds_no_picture() {
    let (clipboard, _host) = clipboard(OperatingSystem::MacOs, Recording::ended(ExitStatus::Code(1)));

    assert_eq!(block_on(clipboard.image()), Ok(None));
}

#[test]
fn a_platform_with_no_pasteboard_is_not_asked_for_a_picture() {
    for operating_system in [OperatingSystem::Linux, OperatingSystem::Windows] {
        let (clipboard, host) = clipboard(operating_system, Recording::ended(ExitStatus::Code(0)));
        assert_eq!(block_on(clipboard.image()), Err(ClipboardError::Unsupported));
        assert!(host.commands().is_empty());
    }
}

#[test]
fn a_script_that_could_not_be_started_is_a_failure_and_not_an_empty_pasteboard() {
    let (clipboard, _host) = clipboard(
        OperatingSystem::MacOs,
        Err(ProcessError::SpawnFailed("no osascript here".to_owned())),
    );

    assert_eq!(block_on(clipboard.image()), Err(ClipboardError::Failed));
}

#[test]
fn each_platform_copies_with_the_program_it_ships() {
    for (operating_system, expected) in [
        (OperatingSystem::MacOs, "pbcopy"),
        (OperatingSystem::Linux, "xclip -selection clipboard"),
    ] {
        let (clipboard, host) = clipboard(operating_system, Recording::ended(ExitStatus::Code(0)));
        assert_eq!(block_on(clipboard.copy("trogonai")), Ok(()));
        assert_eq!(host.words(), [expected]);
    }
}

#[test]
fn a_platform_with_no_clipboard_program_is_not_asked_to_run_one() {
    for operating_system in [OperatingSystem::Windows, OperatingSystem::Wasi, OperatingSystem::Other] {
        let (clipboard, host) = clipboard(operating_system, Recording::ended(ExitStatus::Code(0)));
        assert_eq!(
            block_on(clipboard.copy("trogonai")),
            Err(ClipboardError::Unsupported),
            "nothing was tried, so nothing failed",
        );
        assert!(host.commands().is_empty());
    }
}

#[test]
fn the_text_reaches_the_program_as_its_input_and_not_as_an_argument() {
    let (clipboard, host) = clipboard(OperatingSystem::MacOs, Recording::ended(ExitStatus::Code(0)));
    assert_eq!(block_on(clipboard.copy("a; rm -rf /\nb")), Ok(()));

    let asked = host.only();
    assert!(asked.args.is_empty());
    assert_eq!(asked.stdin.as_deref(), Some(b"a; rm -rf /\nb".as_slice()));
}

#[test]
fn a_copy_the_program_did_not_finish_cleanly_is_a_refused_copy() {
    for reply in [
        Recording::ended(ExitStatus::Code(1)),
        Recording::ended(ExitStatus::Signal(9)),
        Err(ProcessError::NotFound("pbcopy".to_owned())),
        Err(ProcessError::Timeout(FILE_COPY_DEADLINE)),
    ] {
        let (clipboard, _host) = clipboard(OperatingSystem::MacOs, reply);
        assert_eq!(
            block_on(clipboard.copy("trogonai")),
            Err(ClipboardError::Failed),
            "a clipboard is here, and the text is not on it",
        );
    }
}

#[test]
fn a_file_is_put_on_the_pasteboard_only_where_there_is_a_pasteboard() {
    for operating_system in [
        OperatingSystem::Linux,
        OperatingSystem::Windows,
        OperatingSystem::Wasi,
        OperatingSystem::Other,
    ] {
        let (clipboard, host) = clipboard(operating_system, Recording::ended(ExitStatus::Code(0)));
        assert_eq!(
            block_on(clipboard.copy_file(Path::new("/tmp/notes.md"))),
            Err(ClipboardError::Unsupported),
            "clipboard file copying requires macOS",
        );
        assert!(host.commands().is_empty());
    }
}

#[test]
fn the_file_copy_names_the_path_as_an_argument_under_its_own_deadline() {
    let (clipboard, host) = clipboard(OperatingSystem::MacOs, Recording::ended(ExitStatus::Code(0)));
    assert_eq!(block_on(clipboard.copy_file(Path::new("/tmp/notes.md"))), Ok(()));

    let asked = host.only();
    assert_eq!(asked.program, "osascript");
    assert_eq!(asked.args[..3], ["-l", "JavaScript", "-e"]);
    assert_eq!(asked.args[3], PASTEBOARD_SCRIPT);
    assert_eq!(asked.args[4], "/tmp/notes.md");
    assert_eq!(asked.args.len(), 5);
    assert_eq!(asked.timeout, Some(FILE_COPY_DEADLINE));
    assert!(
        asked.stdin.is_none(),
        "the script reads its path from argv, so there is nothing to say on its input",
    );
}

#[test]
#[cfg(unix)]
fn a_path_that_is_not_text_never_reaches_the_program() {
    let (clipboard, host) = clipboard(OperatingSystem::MacOs, Recording::ended(ExitStatus::Code(0)));
    let path = PathBuf::from(OsStr::from_bytes(b"/tmp/\xff.md"));
    assert_eq!(block_on(clipboard.copy_file(&path)), Err(ClipboardError::Failed),);
    assert!(host.commands().is_empty());
}
