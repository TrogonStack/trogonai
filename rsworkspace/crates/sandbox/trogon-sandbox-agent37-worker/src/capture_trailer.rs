/// The line a captured command ends its stderr with: the command's own exit status and whether the deadline
/// stopped it. It is keyed by a per-request token the command cannot know, so output cannot forge it.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct CaptureTrailer {
    pub status: i32,
    pub timed_out: bool,
    stderr: Vec<u8>,
}

impl CaptureTrailer {
    /// Splits the trailer off `stderr`, or returns `None` when the capture never reached its end.
    pub fn split(mut stderr: Vec<u8>, token: &str) -> Option<Self> {
        let needle = format!("\n{token}:");
        let at = stderr
            .windows(needle.len())
            .rposition(|window| window == needle.as_bytes())?;
        let tail = std::str::from_utf8(&stderr[at + needle.len()..]).ok()?;
        let (status, flag) = tail.trim_end().split_once(':')?;
        let status = status.parse().ok()?;
        let timed_out = match flag {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        stderr.truncate(at);
        Some(Self {
            status,
            timed_out,
            stderr,
        })
    }

    /// The stderr the command wrote, without the trailer.
    pub fn into_stderr(self) -> Vec<u8> {
        self.stderr
    }
}
