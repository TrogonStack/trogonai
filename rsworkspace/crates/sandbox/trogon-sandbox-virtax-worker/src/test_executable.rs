use std::path::Path;
use std::process::Command;

/// Writes `body` to an executable file at `path`.
///
/// A shell writes the script and closes it before returning, so no descriptor of this test is open for writing when a
/// concurrent spawn forks: an inherited one would make the script ETXTBSY for the child that execs it.
pub(crate) fn write_executable(path: &Path, body: &str) -> anyhow::Result<()> {
    let written = Command::new("/bin/sh")
        .args(["-c", "printf '%s' \"$1\" > \"$0\" && chmod 700 \"$0\""])
        .arg(path)
        .arg(body)
        .status()?;
    anyhow::ensure!(written.success(), "writing {} failed: {written}", path.display());
    Ok(())
}
