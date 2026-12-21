/// The directory names a workspace walk skips.
pub const IGNORED_DIRECTORY_NAMES: &[&str] = &[
    ".git",
    ".zig-cache",
    "zig-out",
    "node_modules",
    ".next",
    "dist",
    "build",
    "coverage",
];
