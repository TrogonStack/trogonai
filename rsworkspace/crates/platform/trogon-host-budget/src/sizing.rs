//! Default CPU and memory for a command, by what kind of work it is (ADR#0102).
//!
//! The numbers are the benchmark's: a cold build declared 8 CPUs and 3000 MB, an edit
//! loop's rebuild 2 CPUs and 1000 MB. A build whose Cargo target dir already holds a
//! build counts as a rebuild, so it lands in the small lane beside the cold builds.
//!
//! A default CPU above what a lane holds is the daemon's to cut (`Request::fit`), so
//! nothing here clamps it to this process's view of the host.

use std::path::{Path, PathBuf};

use trogon_std::env::{ReadEnv as _, SystemEnv};

use crate::constants;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Size {
    pub kind: Kind,
    pub cpu: u32,
    pub mem_mb: u64,
    /// A Cargo build's target dir when the build names one outside the default
    /// `target/`, possibly in another checkout.
    pub target_dir: Option<PathBuf>,
}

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
        "cargo" => cargo_subcommand(rest).is_some_and(|s| constants::CARGO_BUILDS.contains(&s)),
        "bazel" | "bazelisk" => rest
            .iter()
            .find(|a| constants::BAZEL_COMMANDS.contains(&a.as_str()))
            .is_some_and(|s| matches!(s.as_str(), "build" | "test" | "run" | "coverage")),
        "make" | "gmake" => !rest.iter().any(|a| constants::MAKE_INFO.contains(&a.as_str())),
        "ninja" => !rest
            .iter()
            .any(|a| constants::NINJA_INFO.contains(&a.as_str()) || a.starts_with("-t")),
        _ => false,
    }
}

fn cargo_subcommand(args: &[String]) -> Option<&str> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if constants::CARGO_VALUE_OPTS.contains(&arg.as_str()) {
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
        let var = |k| SystemEnv.var_os(k).map(PathBuf::from);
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

/// Where a Cargo build puts its output.
enum Target {
    /// `--target-dir`, the environment or a `config.toml` names it.
    Named(PathBuf),
    /// The `target/` beside the workspace root above `project`.
    Default { project: PathBuf },
}

/// The target of a Cargo build in `cwd`, in Cargo's order: `--target-dir`, the
/// environment, `.cargo/config.toml` from the project up and then the Cargo home.
fn target_dir(argv: &[String], cwd: &Path, env: &CargoEnv) -> Target {
    let args = own_args(argv);
    // Cargo enters `-C` first; every relative path after that is relative to it.
    let cwd = &flag_value(args, "-C").map_or_else(|| cwd.to_owned(), |dir| cwd.join(dir));
    if let Some(dir) = flag_value(args, "--target-dir") {
        return Target::Named(cwd.join(dir));
    }
    if let Some(dir) = &env.target_dir {
        return Target::Named(cwd.join(dir));
    }
    let project = flag_value(args, "--manifest-path")
        .and_then(|manifest| cwd.join(manifest).parent().map(Path::to_owned))
        .unwrap_or_else(|| cwd.to_owned());
    let configured = project
        .ancestors()
        .find_map(|dir| configured_target(&dir.join(".cargo")))
        .or_else(|| configured_target(env.home.as_deref()?));
    configured.map_or(Target::Default { project }, Target::Named)
}

/// Whether the `target/` beside the workspace root above `project` holds a build.
fn warm_default_target(project: &Path) -> bool {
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
            target_dir: None,
        };
    }
    let target = (program(argv) == "cargo").then(|| target_dir(argv, cwd, env));
    let warm = match &target {
        Some(Target::Named(dir)) => holds_cargo_build(dir),
        Some(Target::Default { project }) => warm_default_target(project),
        None => false,
    };
    let (kind, cpu, mem_mb) = if warm {
        (Kind::Rebuild, 2, 1000)
    } else {
        (Kind::Cold, constants::COLD_CPU, 3000)
    };
    Size {
        kind,
        cpu: jobs(argv).unwrap_or(cpu),
        mem_mb,
        target_dir: match target {
            Some(Target::Named(dir)) => Some(dir),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests;
