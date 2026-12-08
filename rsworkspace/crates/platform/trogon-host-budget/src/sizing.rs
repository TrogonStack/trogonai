//! Default CPU and memory for a command, by what kind of work it is (ADR#0102).
//!
//! The numbers are the benchmark's: a cold build declared 8 CPUs and 3000 MB, an edit
//! loop's rebuild 2 CPUs and 1000 MB. A build whose Cargo target dir already holds a
//! build counts as a rebuild, so it lands in the small lane beside the cold builds.
//!
//! A default CPU above what a lane holds is the daemon's to cut (`Request::fit`), so
//! nothing here clamps it to this process's view of the host.

use std::path::{Path, PathBuf};

use crate::gc::holds_cargo_build;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A build or test with nothing built yet.
    Cold,
    /// A build or test over an existing target dir.
    Rebuild,
    /// Anything that is not a build or test.
    Light,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Cold => "cold",
            Kind::Rebuild => "rebuild",
            Kind::Light => "light",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub kind: Kind,
    pub cpu: u32,
    pub mem_mb: u64,
}

const COLD_CPU: u32 = 8;

/// Build tools: the programs the shim stands in for.
pub const PROGRAMS: &[&str] = &["cargo", "bazel", "bazelisk", "make", "gmake", "ninja"];

/// Cargo subcommands that compile or run tests.
const CARGO_BUILDS: &[&str] = &[
    "b", "bench", "build", "c", "check", "clippy", "doc", "fix", "install", "llvm-cov", "mutants", "nextest", "r",
    "run", "rustc", "rustdoc", "t", "test",
];

/// Cargo options that take a value as the next argument, before the subcommand.
const CARGO_VALUE_OPTS: &[&str] = &["-C", "--config", "-Z", "--color"];

/// Bazel commands; the first argument naming one is the command, past startup options
/// and their values.
const BAZEL_COMMANDS: &[&str] = &[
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
const MAKE_INFO: &[&str] = &[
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
const NINJA_INFO: &[&str] = &["-h", "--help", "--version", "-n"];

/// The arguments for the build tool itself: those before `--`, which go to what it runs.
fn own_args(argv: &[String]) -> &[String] {
    argv.iter().position(|a| a == "--").map_or(argv, |end| &argv[..end])
}

fn program(argv: &[String]) -> &str {
    argv.first()
        .map(|p| Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p))
        .unwrap_or_default()
}

/// Whether `argv` builds or runs tests.
pub fn is_build(argv: &[String]) -> bool {
    let rest = own_args(argv.get(1..).unwrap_or_default());
    match program(argv) {
        "cargo" => cargo_subcommand(rest).is_some_and(|s| CARGO_BUILDS.contains(&s)),
        "bazel" | "bazelisk" => rest
            .iter()
            .find(|a| BAZEL_COMMANDS.contains(&a.as_str()))
            .is_some_and(|s| matches!(s.as_str(), "build" | "test" | "run" | "coverage")),
        "make" | "gmake" => !rest.iter().any(|a| MAKE_INFO.contains(&a.as_str())),
        "ninja" => !rest
            .iter()
            .any(|a| NINJA_INFO.contains(&a.as_str()) || a.starts_with("-t")),
        _ => false,
    }
}

fn cargo_subcommand(args: &[String]) -> Option<&str> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if CARGO_VALUE_OPTS.contains(&arg.as_str()) {
            it.next();
        } else if !arg.starts_with('-') && !arg.starts_with('+') {
            return Some(arg);
        }
    }
    None
}

/// `-j N`, `-jN`, `--jobs N` or `--jobs=N`, as the command asked for it.
fn jobs(argv: &[String]) -> Option<u32> {
    let mut it = own_args(argv).iter();
    while let Some(arg) = it.next() {
        let value = match arg.as_str() {
            "-j" | "--jobs" => it.next().map(String::as_str),
            a => a.strip_prefix("--jobs=").or_else(|| a.strip_prefix("-j")),
        };
        if let Some(n) = value.and_then(|v| v.parse::<u32>().ok()).filter(|&n| n > 0) {
            return Some(n);
        }
    }
    None
}

/// Where the environment points Cargo: `CARGO_TARGET_DIR` (or `CARGO_BUILD_TARGET_DIR`)
/// and the Cargo home whose `config.toml` applies last.
#[derive(Default)]
pub struct CargoEnv {
    pub target_dir: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl CargoEnv {
    pub fn from_process() -> Self {
        let var = |k| std::env::var_os(k).map(PathBuf::from);
        Self {
            target_dir: var("CARGO_TARGET_DIR").or_else(|| var("CARGO_BUILD_TARGET_DIR")),
            home: var("CARGO_HOME").or_else(|| var("HOME").map(|h| h.join(".cargo"))),
        }
    }
}

/// The value of `flag`, as `flag value` or `flag=value`.
fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().enumerate().find_map(|(i, a)| match a.strip_prefix(flag)? {
        "" => args.get(i + 1).map(String::as_str),
        v => v.strip_prefix('='),
    })
}

/// `build.target-dir` in `cargo_dir/config.toml` (or `config`), relative to the
/// directory holding `cargo_dir`.
fn configured_target(cargo_dir: &Path) -> Option<PathBuf> {
    ["config.toml", "config"].iter().find_map(|f| {
        let text = std::fs::read_to_string(cargo_dir.join(f)).ok()?;
        if !text.contains("target-dir") {
            return None;
        }
        let table: toml::Table = text.parse().ok()?;
        let target = table.get("build")?.get("target-dir")?.as_str()?;
        Some(cargo_dir.parent()?.join(target))
    })
}

/// Whether the target dir a Cargo build in `cwd` uses already holds a build. Cargo's
/// order: `--target-dir`, the environment, `.cargo/config.toml` from the project up and
/// then the Cargo home, and last the `target/` beside the workspace root.
fn warm_target(argv: &[String], cwd: &Path, env: &CargoEnv) -> bool {
    let args = own_args(argv);
    if let Some(dir) = flag_value(args, "--target-dir") {
        return holds_cargo_build(&cwd.join(dir));
    }
    if let Some(dir) = &env.target_dir {
        return holds_cargo_build(&cwd.join(dir));
    }
    let project = match (flag_value(args, "-C"), flag_value(args, "--manifest-path")) {
        (_, Some(manifest)) => cwd
            .join(manifest)
            .parent()
            .map_or_else(|| cwd.to_owned(), Path::to_owned),
        (Some(dir), None) => cwd.join(dir),
        (None, None) => cwd.to_owned(),
    };
    let configured = project
        .ancestors()
        .find_map(|dir| configured_target(&dir.join(".cargo")))
        .or_else(|| configured_target(env.home.as_deref()?));
    if let Some(dir) = configured {
        return holds_cargo_build(&dir);
    }
    for dir in project.ancestors() {
        if holds_cargo_build(&dir.join("target")) {
            return true;
        }
        if dir.join(".git").exists() {
            return false;
        }
    }
    false
}

/// What `argv`, run in `cwd`, should ask for.
pub fn size(argv: &[String], cwd: &Path) -> Size {
    size_with(argv, cwd, &CargoEnv::from_process())
}

fn size_with(argv: &[String], cwd: &Path, env: &CargoEnv) -> Size {
    if !is_build(argv) {
        return Size {
            kind: Kind::Light,
            cpu: 1,
            mem_mb: 500,
        };
    }
    let (kind, cpu, mem_mb) = if program(argv) == "cargo" && warm_target(argv, cwd, env) {
        (Kind::Rebuild, 2, 1000)
    } else {
        (Kind::Cold, COLD_CPU, 3000)
    };
    Size {
        kind,
        cpu: jobs(argv).unwrap_or(cpu),
        mem_mb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn sized(s: &str, cwd: &Path) -> Size {
        size_with(&argv(s), cwd, &CargoEnv::default())
    }

    #[test]
    fn builds_and_tests_are_told_apart_from_other_commands() {
        for build in [
            "cargo build",
            "/usr/bin/cargo +nightly -C sub nextest run",
            "cargo --config x=1 clippy --all-targets",
            "cargo fix --allow-dirty",
            "bazel --batch test //...",
            "bazel --output_user_root /cache build //...",
            "make -C dir",
            "make test -- -n",
            "ninja -C out",
        ] {
            assert!(is_build(&argv(build)), "{build}");
        }
        for light in [
            "cargo fmt",
            "cargo metadata",
            "cargo",
            "bazel query //...",
            "bazel --output_base /ob info",
            "git status",
            "sh -c make",
            "make --version",
            "make -n all",
            "ninja -t targets",
            "ninja -tclean",
        ] {
            assert!(!is_build(&argv(light)), "{light}");
        }
    }

    #[test]
    fn a_build_over_an_existing_target_is_a_rebuild() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".git")).unwrap();
        let member = root.path().join("crates/a");
        std::fs::create_dir_all(&member).unwrap();
        let cold = sized("cargo build", &member);
        assert_eq!((cold.kind, cold.cpu, cold.mem_mb), (Kind::Cold, 8, 3000));

        std::fs::create_dir(root.path().join("target")).unwrap();
        std::fs::write(root.path().join("target/CACHEDIR.TAG"), "").unwrap();
        let warm = sized("cargo test -p a", &member);
        assert_eq!((warm.kind, warm.cpu, warm.mem_mb), (Kind::Rebuild, 2, 1000));

        assert_eq!(sized("cargo build --target-dir fresh", &member).kind, Kind::Cold);
        assert_eq!(
            sized("cargo test -- --target-dir fresh", &member).kind,
            Kind::Rebuild,
            "arguments after -- are the test binary's"
        );
    }

    #[test]
    fn the_target_dir_is_found_where_cargo_looks() {
        let root = tempfile::tempdir().unwrap();
        let shared = root.path().join("shared-target");
        std::fs::create_dir(&shared).unwrap();
        std::fs::write(shared.join("CACHEDIR.TAG"), "").unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(project.join(".cargo")).unwrap();
        std::fs::create_dir(project.join(".git")).unwrap();
        std::fs::write(
            project.join(".cargo/config.toml"),
            "[build]\ntarget-dir = \"../shared-target\"\n",
        )
        .unwrap();
        assert_eq!(sized("cargo check", &project).kind, Kind::Rebuild, "config.toml");

        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        assert_eq!(sized("cargo check", &elsewhere).kind, Kind::Cold);
        assert_eq!(sized("cargo -C ../project check", &elsewhere).kind, Kind::Rebuild, "-C");
        assert_eq!(
            sized("cargo check --manifest-path ../project/Cargo.toml", &elsewhere).kind,
            Kind::Rebuild,
            "--manifest-path"
        );
        let env = CargoEnv {
            target_dir: Some(shared),
            home: None,
        };
        assert_eq!(
            size_with(&argv("cargo check"), &elsewhere, &env).kind,
            Kind::Rebuild,
            "environment"
        );
        let home = CargoEnv {
            target_dir: None,
            home: Some(project.join(".cargo")),
        };
        assert_eq!(
            size_with(&argv("cargo check"), &elsewhere, &home).kind,
            Kind::Rebuild,
            "Cargo home"
        );
    }

    #[test]
    fn asked_jobs_set_the_cpu() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(sized("cargo build -j 3", dir.path()).cpu, 3);
        assert_eq!(sized("make -j12", dir.path()).cpu, 12);
        assert_eq!(
            sized("cargo build --jobs=40", dir.path()).cpu,
            40,
            "the daemon cuts it to a lane"
        );
        assert_eq!(
            sized("cargo run -- -j 12", dir.path()).cpu,
            8,
            "-j after -- is the program's"
        );
        assert_eq!(sized("git log -j 9", dir.path()).cpu, 1, "light work stays light");
    }
}
