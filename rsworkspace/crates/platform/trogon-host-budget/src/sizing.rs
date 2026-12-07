//! Default CPU and memory for a command, by what kind of work it is (ADR#0102).
//!
//! The numbers are the benchmark's: a cold build declared 8 CPUs and 3000 MB, an edit
//! loop's rebuild 2 CPUs and 1000 MB. A build whose Cargo target dir already holds a
//! build counts as a rebuild, so it lands in the small lane beside the cold builds.

use std::path::Path;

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
    "b", "bench", "build", "c", "check", "clippy", "doc", "install", "llvm-cov", "mutants", "nextest", "r", "run", "t",
    "test",
];

/// Cargo options that take a value as the next argument, before the subcommand.
const CARGO_VALUE_OPTS: &[&str] = &["-C", "--config", "-Z", "--color"];

fn program(argv: &[String]) -> &str {
    argv.first()
        .map(|p| Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p))
        .unwrap_or_default()
}

/// Whether `argv` builds or runs tests.
pub fn is_build(argv: &[String]) -> bool {
    let rest = argv.get(1..).unwrap_or_default();
    match program(argv) {
        "cargo" => cargo_subcommand(rest).is_some_and(|s| CARGO_BUILDS.contains(&s)),
        "bazel" | "bazelisk" => rest
            .iter()
            .find(|a| !a.starts_with('-'))
            .is_some_and(|s| matches!(s.as_str(), "build" | "test" | "run" | "coverage")),
        "make" | "gmake" | "ninja" => true,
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
    let mut it = argv.iter();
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

/// Whether the target dir a Cargo build in `cwd` uses already holds a build:
/// `--target-dir`, then `CARGO_TARGET_DIR`, then any `target/` up to the checkout root.
fn warm_target(argv: &[String], cwd: &Path, env_target: Option<&str>) -> bool {
    let flag = argv
        .iter()
        .enumerate()
        .find_map(|(i, a)| match a.strip_prefix("--target-dir") {
            Some("") => argv.get(i + 1).cloned(),
            Some(v) => v.strip_prefix('=').map(String::from),
            None => None,
        });
    if let Some(dir) = flag.or_else(|| env_target.map(String::from)) {
        return holds_cargo_build(&cwd.join(dir));
    }
    for dir in cwd.ancestors() {
        if holds_cargo_build(&dir.join("target")) {
            return true;
        }
        if dir.join(".git").exists() {
            return false;
        }
    }
    false
}

/// What `argv`, run in `cwd`, should ask for on a host with `host_cpu` CPUs.
pub fn size(argv: &[String], cwd: &Path, host_cpu: u32) -> Size {
    size_with(argv, cwd, host_cpu, std::env::var("CARGO_TARGET_DIR").ok().as_deref())
}

fn size_with(argv: &[String], cwd: &Path, host_cpu: u32, env_target: Option<&str>) -> Size {
    if !is_build(argv) {
        return Size {
            kind: Kind::Light,
            cpu: 1,
            mem_mb: 500,
        };
    }
    let (kind, cpu, mem_mb) = if program(argv) == "cargo" && warm_target(argv, cwd, env_target) {
        (Kind::Rebuild, 2, 1000)
    } else {
        (Kind::Cold, COLD_CPU, 3000)
    };
    Size {
        kind,
        cpu: jobs(argv).unwrap_or(cpu).clamp(1, host_cpu.max(1)),
        mem_mb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn builds_and_tests_are_told_apart_from_other_commands() {
        for build in [
            "cargo build",
            "/usr/bin/cargo +nightly -C sub nextest run",
            "cargo --config x=1 clippy --all-targets",
            "bazel --batch test //...",
            "make -C dir",
        ] {
            assert!(is_build(&argv(build)), "{build}");
        }
        for light in [
            "cargo fmt",
            "cargo metadata",
            "cargo",
            "bazel query //...",
            "git status",
            "sh -c make",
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
        let cold = size_with(&argv("cargo build"), &member, 16, None);
        assert_eq!((cold.kind, cold.cpu, cold.mem_mb), (Kind::Cold, 8, 3000));

        std::fs::create_dir(root.path().join("target")).unwrap();
        std::fs::write(root.path().join("target/CACHEDIR.TAG"), "").unwrap();
        let warm = size_with(&argv("cargo test -p a"), &member, 16, None);
        assert_eq!((warm.kind, warm.cpu, warm.mem_mb), (Kind::Rebuild, 2, 1000));

        let elsewhere = size_with(&argv("cargo build --target-dir fresh"), &member, 16, None);
        assert_eq!(elsewhere.kind, Kind::Cold);
    }

    #[test]
    fn asked_jobs_win_within_the_host() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(size_with(&argv("cargo build -j 3"), dir.path(), 16, None).cpu, 3);
        assert_eq!(size_with(&argv("make -j12"), dir.path(), 16, None).cpu, 12);
        assert_eq!(size_with(&argv("cargo build --jobs=40"), dir.path(), 16, None).cpu, 16);
        assert_eq!(size_with(&argv("cargo build"), dir.path(), 4, None).cpu, 4);
        assert_eq!(
            size_with(&argv("git log -j 9"), dir.path(), 16, None).cpu,
            1,
            "light work stays light"
        );
    }
}
