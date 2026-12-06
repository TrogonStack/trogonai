/// The longest a revision may be.
pub const MAX_REVISION_BYTES: usize = 64;

/// The shortest a revision may be, and the least of it that has to match
/// before two builds are called the same build.
pub const MIN_REVISION_BYTES: usize = 7;

/// Source revision this build was stamped with, or an empty string when
/// unstamped.
///
/// This crate's `build.rs` takes the stamp, so every crate that reports the
/// build's revision reads this one constant rather than its own
/// `option_env!`, which a `cargo:rustc-env` from another crate never reaches.
/// A `TROGONAI_AGENT_GIT_COMMIT` set for the build wins over the commit the
/// script found.
pub const BUILD_REVISION: &str = match option_env!("TROGONAI_AGENT_GIT_COMMIT") {
    Some(revision) => revision,
    None => match option_env!("TROGONAI_AGENT_GIT_COMMIT_DETECTED") {
        Some(revision) => revision,
        None => "",
    },
};

/// How much of a revision is enough to show a person.
pub(crate) const SHORT_REVISION_CHARS: usize = 12;

/// What a build with no revision stamped into it says instead.
pub const UNSTAMPED: &str = "unknown";
