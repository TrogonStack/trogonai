//! A [`Clipboard`] that copies by running the program the platform provides.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::clipboard::{Clipboard, ClipboardError};
use crate::process::{Command, ProcessSpawn};
use crate::{OperatingSystem, Target};

/// How long a file copy is given before the copy is called off.
///
/// It is a deadline rather than a wait because the pasteboard server, not the script, decides
/// when the write finishes, and a copy nobody is waiting for any more is worth less than a
/// session that keeps answering.
pub const FILE_COPY_DEADLINE: Duration = Duration::from_secs(5);

/// Copies by handing the value to the clipboard program this platform ships.
pub struct ProgramClipboard {
    process: Arc<dyn ProcessSpawn>,
    operating_system: OperatingSystem,
}

impl ProgramClipboard {
    /// A clipboard reached through this operating system's program.
    #[must_use]
    pub fn new(process: Arc<dyn ProcessSpawn>, operating_system: OperatingSystem) -> Self {
        Self {
            process,
            operating_system,
        }
    }

    /// A clipboard for the platform underneath this build.
    #[must_use]
    pub fn for_current_target(process: Arc<dyn ProcessSpawn>) -> Self {
        Self::new(process, Target::current().operating_system())
    }

    /// Runs a prepared command and reads its exit as the whole answer.
    ///
    /// A program that could not be started and one that ran and refused are the same answer to
    /// the caller: there is a clipboard here and the value is not on it.
    async fn handed_over(&self, command: Command) -> Result<(), ClipboardError> {
        match self.process.run(command).await {
            Ok(output) if output.status.is_success() => Ok(()),
            Ok(_) | Err(_) => Err(ClipboardError::Failed),
        }
    }
}

#[async_trait]
impl Clipboard for ProgramClipboard {
    async fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        let Some(mut command) = copy_command(self.operating_system) else {
            return Err(ClipboardError::Unsupported);
        };
        command.stdin = Some(text.as_bytes().to_vec());
        self.handed_over(command).await
    }

    async fn copy_file(&self, path: &Path) -> Result<(), ClipboardError> {
        if self.operating_system != OperatingSystem::MacOs {
            return Err(ClipboardError::Unsupported);
        }
        // An argument vector is text, so a path that is not text cannot be named
        // to the program. The clipboard is there and the file did not reach it,
        // which is a refused copy rather than a missing clipboard.
        let named = path.to_str().ok_or(ClipboardError::Failed)?;
        self.handed_over(
            Command::new("osascript")
                .arg("-l")
                .arg("JavaScript")
                .arg("-e")
                .arg(PASTEBOARD_SCRIPT)
                .arg(named)
                .timeout(FILE_COPY_DEADLINE),
        )
        .await
    }

    async fn image(&self) -> Result<Option<Vec<u8>>, ClipboardError> {
        if self.operating_system != OperatingSystem::MacOs {
            return Err(ClipboardError::Unsupported);
        }
        let asked = Command::new("osascript")
            .arg("-e")
            .arg(CLIPBOARD_IMAGE_SCRIPT)
            .timeout(FILE_COPY_DEADLINE);
        let Ok(output) = self.process.run(asked).await else {
            return Err(ClipboardError::Failed);
        };
        if !output.status.is_success() {
            return Ok(None);
        }
        Ok(decode_pasteboard_png(&output.stdout))
    }
}

/// The one line of AppleScript that reads the pasteboard's picture.
///
/// Asking for the value itself skips the file, the directory it needed and the cleanup that
/// went with it: `osascript` prints a raw record for a value it cannot render as text, and a
/// PNG is one of those.
const CLIPBOARD_IMAGE_SCRIPT: &str = "the clipboard as «class PNGf»";

/// The bytes inside the `«data PNGf...»` record `osascript` prints.
///
/// Anything else on the output is a clipboard holding something that is not a
/// picture, which is not an image rather than a failure.
fn decode_pasteboard_png(stdout: &[u8]) -> Option<Vec<u8>> {
    let printed = str::from_utf8(stdout).ok()?.trim();
    let body = printed.strip_prefix("«data PNGf")?.strip_suffix('»')?.trim();
    if body.len() % 2 != 0 || body.is_empty() {
        return None;
    }
    trogonai_harness_types::hex::decode(body)
}

/// The program this platform copies text with, where there is one.
///
/// The text travels on the program's input rather than in its argument vector, so text holding
/// a quote, a semicolon or a newline is a value being copied and never a second command.
fn copy_command(operating_system: OperatingSystem) -> Option<Command> {
    match operating_system {
        OperatingSystem::MacOs => Some(Command::new("pbcopy")),
        OperatingSystem::Linux => Some(Command::new("xclip").arg("-selection").arg("clipboard")),
        OperatingSystem::Windows | OperatingSystem::Wasi | OperatingSystem::Other => None,
    }
}

/// It publishes the file eagerly under both types a macOS paste target looks
/// for, then reads both back and throws if either is not what it wrote. The
/// eager publish is the point: the pasteboard server has to own the value
/// outright, because the process that put it there is gone a moment later.
const PASTEBOARD_SCRIPT: &str = r#"function run(argv) {
  ObjC.import("AppKit");
  var url = $.NSURL.fileURLWithPath(argv[0]).standardizedURL;
  var expected = ObjC.unwrap(url.absoluteString);
  var pb = $.NSPasteboard.generalPasteboard;
  pb.clearContents;
  if (!pb.setStringForType(expected, "public.file-url")) {
    throw new Error("public.file-url materialization failed");
  }
  var files = $.NSArray.arrayWithObject(argv[0]);
  if (!pb.setPropertyListForType(files, "NSFilenamesPboardType")) {
    throw new Error("NSFilenamesPboardType materialization failed");
  }
  var copiedValue = pb.stringForType("public.file-url");
  if (!copiedValue) throw new Error("public.file-url readback missing");
  var copied = ObjC.unwrap(copiedValue);
  if (copied !== expected) throw new Error("public.file-url readback mismatch");
  var copiedFiles = ObjC.deepUnwrap(pb.propertyListForType("NSFilenamesPboardType"));
  if (!copiedFiles || copiedFiles.length !== 1 || copiedFiles[0] !== argv[0]) {
    throw new Error("NSFilenamesPboardType readback mismatch");
  }
}"#;

#[cfg(test)]
mod tests {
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
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::path::PathBuf;

        let (clipboard, host) = clipboard(OperatingSystem::MacOs, Recording::ended(ExitStatus::Code(0)));
        let path = PathBuf::from(OsStr::from_bytes(b"/tmp/\xff.md"));
        assert_eq!(block_on(clipboard.copy_file(&path)), Err(ClipboardError::Failed),);
        assert!(host.commands().is_empty());
    }
}
