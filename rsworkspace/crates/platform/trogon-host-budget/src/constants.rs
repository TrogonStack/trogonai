//! The crate's fixed values: lanes, build-tool names and the sizing tables.

/// The ADR's split: builds asking for 4 or more CPUs reserve the host's slots, and
/// smaller work shares a 4-token jobserver on top.
pub(crate) const DEFAULT_LANES: [&str; 2] = ["big=slots,min-cpu=4", "small=pool:4"];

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
