//! The machine's own shell startup snapshot owner.

use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host_native::NativeProcessSpawn;
use trogonai_harness_host_native::clock::SystemClock;
use trogonai_harness_host_native::entropy::SystemEntropy;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_tooling::shell_snapshot::{
    FileStamp, ShellCapture, ShellSnapshots, StartupDirectories, StartupFileStamps, install,
};

/// Startup file stamps read from the file system, following links the way a
/// shell sourcing the file would.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeStartupFileStamps;

impl StartupFileStamps for NativeStartupFileStamps {
    fn stamp(&self, path: &Path) -> Option<FileStamp> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(FileStamp {
            inode: metadata.ino(),
            size: metadata.size(),
            modified_ns: nanoseconds(metadata.mtime(), metadata.mtime_nsec()),
            changed_ns: nanoseconds(metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

fn nanoseconds(seconds: i64, nanos: i64) -> i128 {
    i128::from(seconds) * 1_000_000_000 + i128::from(nanos)
}

/// Shares one startup snapshot owner across every user-profile command this
/// process runs on this machine, tracing each capture in `tracer`.
///
/// # Errors
///
/// Whatever opening the entropy device failed with; nothing is installed then
/// and every command reads its startup files itself.
pub fn install_native_shell_snapshots(
    home: Option<PathBuf>,
    zdotdir: Option<PathBuf>,
    target_os: TargetOs,
    tracer: Arc<Tracer>,
) -> io::Result<()> {
    let entropy = Arc::new(SystemEntropy::open()?);
    let capture = ShellCapture::new(
        Arc::new(NativeProcessSpawn::new()),
        entropy.clone(),
        Arc::new(SystemClock::new()),
        target_os,
    )
    .traced_by(tracer);
    install(ShellSnapshots::new(
        Arc::new(capture),
        Arc::new(NativeStartupFileStamps),
        entropy,
        StartupDirectories::new(home, zdotdir),
    ));
    Ok(())
}

#[cfg(test)]
mod tests;
