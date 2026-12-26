use trogon_sandbox_wasmkernel_protocol::Who;

use crate::constants::SHORT_ANSWER_BYTES;
use crate::files::constants::WRITE;
use crate::files::list::flag;
use crate::files::read::shell_number;
use crate::files::script_check::checked;
use crate::files::{FileError, FilePath};
use crate::lease::Lease;

/// Where and how bytes go into a file.
#[derive(Debug, Clone, Copy)]
pub(super) struct Write {
    pub(super) offset: u64,
    pub(super) truncate: bool,
    pub(super) mode: Option<u32>,
    pub(super) make_folders: bool,
}

impl Write {
    /// Writes `data` and returns the size the file has then.
    pub(super) async fn apply(self, lease: &Lease, who: Who, path: &FilePath, data: Vec<u8>) -> Result<u64, FileError> {
        let mode = self.mode.map(|mode| format!("{:o}", mode & 0o7777)).unwrap_or_default();
        let folder = if self.make_folders { path.folder() } else { "" };
        let offset = shell_number(self.offset);
        let args = [path.absolute(), &offset, flag(self.truncate), &mode, folder];
        let output = checked(lease.script(WRITE, &args, data, who, SHORT_ANSWER_BYTES).await?, path)?;
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .map_err(|_| FileError::Unreadable)
    }
}
