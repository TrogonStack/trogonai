use crate::ROOT;
use std::path::Path;
use trogonai_harness_host::memory::MemoryFileSystem;
pub const BEFORE: &str = "# Keep this comment\nport=3000\ndebug=true\n";
pub const AFTER: &str = "# Keep this comment\nport=8080\ndebug=false\n";
pub const MARKER: &str = "KEEP-GUIDANCE-ONCE";
pub const APP: &str = "/work/app.conf";
fn long() -> String {
    format!(
        "FIRST-LINE\n{}CUT-HERE{}\nLAST-LINE\n",
        "x".repeat(30_000),
        "y".repeat(30_000)
    )
}

pub fn seed(app: &str) -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory(ROOT)
        .with_directory("/home")
        .with_directory("/private")
        .with_file(APP, app)
        .with_file("/work/AGENTS.md", MARKER)
        .with_file("/work/long.txt", long())
}
pub fn matches(files: &MemoryFileSystem, updated: bool) -> bool {
    let expected = seed(if updated { AFTER } else { BEFORE });
    let actual = files
        .paths()
        .into_iter()
        .filter(|p| p.starts_with(Path::new(ROOT)))
        .collect::<Vec<_>>();
    actual == expected.paths()
        && actual
            .iter()
            .all(|p| files.snapshot(p) == expected.snapshot(p))
}
