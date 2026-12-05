pub(super) const MAX_COMMAND_BYTES: usize = 8 * 1024;

pub(super) const MAX_LS_OPERANDS: usize = 64;

pub(super) const MAX_GIT_PATHSPECS: usize = 64;

pub(super) const MAX_LINE_COUNT: usize = 10_000;

pub(super) const MAX_GIT_LOG_COUNT: usize = 1_000;

/// What direct read-only git adds after the runtime's own prelude.
///
/// Read-only inspection never needs a transport, and a partial clone fetches
/// missing objects on demand through whichever one its config names. The
/// environment asks git not to, but a git that predates `GIT_NO_LAZY_FETCH`
/// ignores that; this setting reaches the fetch git starts for itself and
/// closes every transport whatever the version.
pub(super) const DIRECT_GIT_TRANSPORTS_OFF: &[&str] = &["-c", "protocol.allow=never"];

/// How many pipeline stages a direct plan may describe.
pub const MAX_DIRECT_PIPELINE_STAGES: usize = 8;

/// Options `git fetch` may use without review. git accepts any unambiguous
/// prefix of a long option, so an option spelled any other way goes to
/// review. That keeps out `--upload-pack`, which names a command for git to
/// run, and the prune options, which delete remote-tracking branches.
pub(super) const REVERSIBLE_GIT_FETCH_FLAGS: &[&str] = &[
    "--all",
    "--tags",
    "-t",
    "--no-tags",
    "-n",
    "--quiet",
    "-q",
    "--verbose",
    "-v",
    "--dry-run",
    "--force",
    "-f",
    "--unshallow",
    "--update-shallow",
    "--progress",
    "--multiple",
    "--atomic",
    "--append",
    "-a",
    "--porcelain",
    "--show-forced-updates",
    "--no-show-forced-updates",
    "--write-fetch-head",
    "--no-write-fetch-head",
    "--set-upstream",
    "--refetch",
    "--prefetch",
    "--ipv4",
    "-4",
    "--ipv6",
    "-6",
    "--recurse-submodules",
    "--no-recurse-submodules",
];

/// Options that take a value, accepted only as `--name=value`. `--filter`
/// is left out: it turns a full clone into a partial clone for good.
pub(super) const REVERSIBLE_GIT_FETCH_VALUE_OPTIONS: &[&str] = &[
    "--depth=",
    "--deepen=",
    "--shallow-since=",
    "--shallow-exclude=",
    "--jobs=",
    "--recurse-submodules=",
];

pub(super) const BUILTIN_GIT_URL_SCHEMES: &[&str] = &["file", "git", "ssh", "git+ssh", "ssh+git", "http", "https"];
