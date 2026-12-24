//! The crate's fixed values: lanes, build-tool names and the sizing tables.

/// The ADR's split: builds asking for 4 or more CPUs reserve the host's slots, and
/// smaller work shares a 4-token jobserver on top.
pub(crate) const DEFAULT_LANES: [&str; 2] = ["big=slots,min-cpu=4", "small=pool:4"];

/// 64-bit FNV-1a, which names a socket's command scopes the same way in every build.
pub(crate) const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
pub(crate) const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// How long a killed command scope may take to empty before the daemon gives up on it.
#[cfg(target_os = "linux")]
pub(crate) const SCOPE_EMPTY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How often the daemon checks whether a reclaimed command has ended.
#[cfg(target_os = "linux")]
pub(crate) const ADOPTED_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// How long a client has to confirm it got its command's exit code. One that does not
/// (stopped, or killed just then) has its lease logged as not clean, and released.
pub(crate) const COLLECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a client whose daemon went away waits for the next one to listen.
pub(crate) const RECONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
pub(crate) const RECONNECT_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// The CPU a cold build asks for.
pub(crate) const COLD_CPU: u32 = 8;

/// Build tools: the programs the shim stands in for.
pub(crate) const PROGRAMS: &[&str] = &["cargo", "bazel", "bazelisk", "make", "gmake", "ninja"];

/// Cargo subcommands that compile or run tests.
pub(crate) const CARGO_BUILDS: &[&str] = &[
    "b", "bench", "build", "c", "check", "clippy", "doc", "fix", "install", "llvm-cov", "mutants", "nextest", "r",
    "run", "rustc", "rustdoc", "t", "test",
];

/// Cargo options that take a value as the next argument, before the subcommand.
pub(crate) const CARGO_VALUE_OPTS: &[&str] = &["-C", "--config", "-Z", "--color"];

/// Bazel commands; the first argument naming one is the command, past startup options
/// and their values.
pub(crate) const BAZEL_COMMANDS: &[&str] = &[
    "analyze-profile",
    "aquery",
    "build",
    "canonicalize-flags",
    "clean",
    "config",
    "coverage",
    "cquery",
    "dump",
    "fetch",
    "help",
    "info",
    "license",
    "mobile-install",
    "mod",
    "print_action",
    "query",
    "run",
    "shutdown",
    "sync",
    "test",
    "vendor",
    "version",
];

/// Make and Ninja options that only print or check, never build.
pub(crate) const MAKE_INFO: &[&str] = &[
    "-h",
    "--help",
    "-v",
    "--version",
    "-n",
    "--dry-run",
    "--just-print",
    "--recon",
    "-q",
    "--question",
    "-p",
    "--print-data-base",
];

/// Ninja's, besides `-t TOOL` (or `-tTOOL`).
pub(crate) const NINJA_INFO: &[&str] = &["-h", "--help", "--version", "-n"];

/// Directories `gc` never descends into while looking for target dirs.
pub(crate) const GC_SKIP_DIRS: &[&str] = &[".git", "node_modules", ".jj"];
