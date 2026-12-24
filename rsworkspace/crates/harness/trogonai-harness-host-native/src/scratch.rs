//! A directory a test owns and takes away again.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A directory under the platform's temporary root, removed when it is dropped.
pub struct TempTree {
    root: PathBuf,
}

impl TempTree {
    /// Creates an empty directory nothing else is using.
    pub fn new(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let ordinal = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("trogonai-host-native-{label}-{stamp}-{ordinal}"));
        std::fs::create_dir_all(&root).expect("the platform's temporary directory is writable");
        Self { root }
    }

    /// The directory itself.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A path inside it, which need not exist.
    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A socket path short enough for `sockaddr_un`, removed when it is dropped.
///
/// Not [`TempTree`]: that helper's directory name carries a nanosecond
/// timestamp and the test's own label, comfortably inside a filesystem
/// path's limits and nowhere near `sockaddr_un`'s much shorter one.
#[cfg(unix)]
pub struct ShortSocket {
    path: PathBuf,
}

#[cfg(unix)]
impl ShortSocket {
    /// A fresh path, `prefix` naming the test module that owns it.
    pub fn new(prefix: &str) -> Self {
        let ordinal = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{ordinal}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Self { path }
    }

    /// The socket path, which nothing is bound to yet.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(unix)]
impl Drop for ShortSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
