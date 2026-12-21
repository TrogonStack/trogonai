//! The names a session may have and the paths those names lead to.

use crate::constants::SESSION_ID_RANDOM_BYTES;
pub use crate::constants::SESSION_JSON_FILE;
pub use crate::constants::SESSION_SUMMARY_FILE;
use crate::constants::TERMINAL_SESSION_ID_PREFIX;
use crate::constants::TERMINAL_SESSION_ID_RANDOM_BYTES;
use std::fmt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use trogonai_harness_host::Entropy;
use trogonai_harness_text::base64::encode_url_safe_no_pad;
use trogonai_harness_types::SessionId;
use trogonai_harness_workspace::MAX_PATH_BYTES;

/// Mints an identifier for a conversation session nobody has named yet.
///
/// Nine random bytes, URL-safe base64 without padding: twelve characters that
/// are one path component and say nothing about the wall clock. A draw that
/// would start with `-` is drawn again, so no command line reads the id as a
/// flag. The `clock` argument is kept so existing callers still compile; the
/// pin no longer reads it when minting.
#[must_use]
pub fn generate_session_id(_clock: &dyn trogonai_harness_host::Clock, entropy: &dyn Entropy) -> SessionId {
    let mut random = [0u8; SESSION_ID_RANDOM_BYTES];
    let minted = loop {
        entropy.fill(&mut random);
        let minted = encode_url_safe_no_pad(&random);
        if !minted.starts_with('-') {
            break minted;
        }
    };
    debug_assert_eq!(minted.len(), 12);
    minted_session_id(minted)
}

/// Mints an identifier for a terminal session.
///
/// Sixteen random bytes after the `shell-` prefix, matching
/// `generateTerminalSessionId` on the pin.
#[must_use]
pub fn generate_terminal_session_id(entropy: &dyn Entropy) -> SessionId {
    let mut random = [0u8; TERMINAL_SESSION_ID_RANDOM_BYTES];
    entropy.fill(&mut random);
    let encoded = encode_url_safe_no_pad(&random);
    debug_assert_eq!(encoded.len(), 22);
    let minted = format!("{TERMINAL_SESSION_ID_PREFIX}{encoded}");
    minted_session_id(minted)
}

/// The name a recovery of `source` gives its copy on its `attempt`th try.
///
/// The name is the provenance: a recovery stopped after it moved its copy into place, and before
/// anything pointed at it, leaves that copy under a name the next recovery of the same session
/// works out again, finds, and takes up rather than minting another. It is the same twelve
/// characters a minted name has, drawn from a digest instead of from entropy, so sessions written
/// before this kept loading unchanged. A digest whose name would start with `-` is hashed again
/// until it does not, so every name that never started with one is the name it always was.
#[must_use]
pub(crate) fn recovered_session_id(source: &SessionId, attempt: u8) -> SessionId {
    let mut digest = Sha256::new()
        .chain_update(b"trogonai recovered session\0")
        .chain_update(source.as_str().as_bytes())
        .chain_update([attempt])
        .finalize();
    loop {
        let derived = encode_url_safe_no_pad(&digest[..SESSION_ID_RANDOM_BYTES]);
        if !derived.starts_with('-') {
            return minted_session_id(derived);
        }
        digest = Sha256::digest(digest);
    }
}

/// A freshly minted identifier as a session id.
#[expect(
    clippy::expect_used,
    reason = "minted ids are `shell-` or nothing followed by url-safe base64, which holds only letters, digits, `-` and `_`, far under the session id length limit"
)]
fn minted_session_id(minted: String) -> SessionId {
    SessionId::new(minted).expect("url-safe base64 names a directory")
}

/// The directory a session's files live in.
#[must_use]
pub fn session_dir(sessions_dir: &Path, session_id: &SessionId) -> PathBuf {
    sessions_dir.join(session_id.as_str())
}

/// The file inside that directory holding the session itself.
#[must_use]
pub fn session_json(sessions_dir: &Path, session_id: &SessionId) -> PathBuf {
    session_dir(sessions_dir, session_id).join(SESSION_JSON_FILE)
}

/// The aggregate summary cache for a sessions directory.
#[must_use]
pub fn summary(sessions_dir: &Path) -> PathBuf {
    sessions_dir.join(SESSION_SUMMARY_FILE)
}

/// The project a session belongs to, in the one spelling the runtime compares by.
///
/// A root arrives from a shell that may or may not have put a slash on the end,
/// and two runs of the runtime in the same project have to agree they are in the same
/// project, so the trailing slashes come off on the way in. What is left has to
/// be absolute: a relative root means something different depending on where the runtime
/// was started, which is exactly what a durable key cannot do.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkspaceRoot(String);

impl WorkspaceRoot {
    /// The root this text names, or `None` if it names no fixed place.
    #[must_use]
    pub fn new(raw: &str) -> Option<Self> {
        let normalized = normalize(raw);
        if normalized.is_empty()
            || normalized.len() > MAX_PATH_BYTES
            || !trogonai_harness_types::path::is_absolute(Path::new(normalized))
        {
            return None;
        }
        Some(Self(normalized.to_owned()))
    }

    /// The root as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The root as a path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for WorkspaceRoot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<Path> for WorkspaceRoot {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

/// Drops trailing separators, keeping at least one character.
///
/// A root of `/` is a root; a root of `///` is the same one spelled longer.
fn normalize(raw: &str) -> &str {
    let mut end = raw.len();
    while end > 1 && raw.as_bytes()[end - 1] == b'/' {
        end -= 1;
    }
    &raw[..end]
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
