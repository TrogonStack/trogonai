#![allow(clippy::expect_used, clippy::panic)]
//! The programs the planner reviews for direct runs, planned from the command
//! line an agent writes and run for real through the direct executor.
//!
//! A unit test can only show the argv a plan holds; this shows that argv does
//! what the command line meant on the machine running the tests.

#![cfg(unix)]

use std::path::{Path, PathBuf};

use futures_executor::block_on;
use trogonai_harness_host_native::{NativeProcessSpawn, SystemClock};
use trogonai_harness_permissions::command_effect::{Admission, TargetOs, plan};
use trogonai_harness_tooling::command_contract::RunCommandResult;
use trogonai_harness_tooling::direct_execution::{DirectRun, Unwatched, execute_direct_read_only};

struct Workspace(PathBuf);

impl Workspace {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("trogonai-direct-programs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, body) in [
            ("src/lib.rs", "pub fn f() {}\n"),
            ("src/main.rs", "fn main() {}\n"),
            ("README.md", "hello\n"),
            ("empty/.keep", ""),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
            std::fs::write(path, body).expect("a file");
        }
        Self(root.canonicalize().expect("the workspace exists"))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Plans `command` as this platform would and runs the plan.
    fn run(&self, command: &str) -> RunCommandResult {
        let cwd = self.path().display().to_string();
        let Admission::DirectReadOnly(direct) = plan(command, &cwd, false, TargetOs::current()) else {
            panic!("{command:?} does not plan as a direct read-only run");
        };
        block_on(execute_direct_read_only(
            &DirectRun::of(&direct),
            &NativeProcessSpawn::new(),
            &SystemClock::new(),
            &mut Unwatched,
        ))
        .expect("the direct run produced a result")
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn exit_code(result: &RunCommandResult) -> Option<i64> {
    result.command_result.as_ref().and_then(|r| r.exit_code)
}

/// The lines the command wrote to standard output, out of the text the model
/// is shown.
fn lines(result: &RunCommandResult) -> Vec<String> {
    let mut inside = false;
    let mut kept = Vec::new();
    for line in result.output.lines() {
        match line {
            "<stdout>" => inside = true,
            "</stdout>" => inside = false,
            _ if inside => kept.push(line.to_owned()),
            _ => {}
        }
    }
    kept
}

#[test]
fn find_lists_the_files_its_tests_select() {
    let workspace = Workspace::new("find");
    let found = workspace.run("find . -name '*.rs' -type f | sort");
    assert_eq!(exit_code(&found), Some(0), "{}", found.output);
    assert_eq!(lines(&found), ["./src/lib.rs", "./src/main.rs"]);
}

#[test]
fn find_with_no_starting_point_searches_the_working_directory() {
    let workspace = Workspace::new("find-dot");
    let found = workspace.run("find -maxdepth 1 -type d -empty");
    assert_eq!(exit_code(&found), Some(0), "{}", found.output);
    assert_eq!(lines(&found), Vec::<String>::new());
    let found = workspace.run("find -type d -name empty");
    assert_eq!(lines(&found), ["./empty"]);
}

#[test]
fn sort_uniq_and_cut_transform_what_reaches_them() {
    let workspace = Workspace::new("filters");
    // How wide `uniq -c` pads its count differs between BSD and GNU, so the
    // count is read back as a number.
    let counted = workspace.run(r"printf 'b 2\na 1\nb 2\n' | sort | uniq -c");
    assert_eq!(exit_code(&counted), Some(0), "{}", counted.output);
    let counted: Vec<(String, String)> = lines(&counted)
        .iter()
        .map(|line| {
            let (count, rest) = line.trim_start().split_once(' ').expect("a count");
            (count.to_owned(), rest.to_owned())
        })
        .collect();
    assert_eq!(counted, [("1".into(), "a 1".into()), ("2".into(), "b 2".into())]);
    assert_eq!(lines(&workspace.run(r"printf 'abcdef\n' | cut -c2-4")), ["bcd"]);
    let fields = workspace.run(r"printf 'x 3\ny 10\n' | sort -rn -k2 -t ' ' | cut -d ' ' -f1");
    assert_eq!(lines(&fields), ["y", "x"]);
}

#[test]
fn a_head_count_written_as_a_flag_keeps_that_many_lines() {
    let workspace = Workspace::new("head");
    let first = workspace.run("find src -type f | sort | head -1");
    assert_eq!(lines(&first), ["src/lib.rs"]);
    let last = workspace.run("find src -type f | sort | tail -1");
    assert_eq!(lines(&last), ["src/main.rs"]);
}

#[test]
fn ls_runs_with_the_display_and_order_flags() {
    let workspace = Workspace::new("ls");
    let listed = workspace.run("ls -lhtrS src");
    assert_eq!(exit_code(&listed), Some(0), "{}", listed.output);
    assert!(listed.output.contains("lib.rs"), "{}", listed.output);
    assert!(listed.output.contains("main.rs"), "{}", listed.output);
}

#[test]
fn true_and_false_end_with_their_status_and_nothing_else() {
    let workspace = Workspace::new("constants");
    let succeeded = workspace.run("true");
    assert_eq!(exit_code(&succeeded), Some(0));
    assert!(lines(&succeeded).is_empty(), "{}", succeeded.output);
    let failed = workspace.run("false");
    assert_eq!(exit_code(&failed), Some(1));
}
