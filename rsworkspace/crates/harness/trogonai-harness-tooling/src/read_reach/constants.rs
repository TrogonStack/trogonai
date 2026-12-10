/// Directories, and runs of them, that hold dependency sources.
pub(super) const DEPENDENCY_LOCATIONS: &[&[&str]] = &[
    &["node_modules"],
    &["site-packages"],
    &["dist-packages"],
    &[".cargo", "registry", "src"],
    &["cargo", "registry", "src"],
    &[".cargo", "git", "checkouts"],
    &["lib", "rustlib", "src"],
    &["go", "pkg", "mod"],
    &[".m2", "repository"],
];
