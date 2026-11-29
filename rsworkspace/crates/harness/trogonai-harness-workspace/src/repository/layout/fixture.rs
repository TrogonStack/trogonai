use trogonai_harness_host::memory::MemoryFileSystem;

/// A minimal git directory at `git_dir`.
pub(crate) fn with_git_dir(files: MemoryFileSystem, git_dir: &str) -> MemoryFileSystem {
    files
        .with_file(format!("{git_dir}/HEAD"), "ref: refs/heads/main\n")
        .with_directory(format!("{git_dir}/objects"))
        .with_directory(format!("{git_dir}/refs"))
}
