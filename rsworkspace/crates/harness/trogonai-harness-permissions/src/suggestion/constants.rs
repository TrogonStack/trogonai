/// Permissions a workspace-wide path grant is offered under.
///
/// Approving one read of one file is almost never what the user means; approving the workspace
/// for the active path permissions is.
pub const PATH_ALWAYS_PERMISSIONS: [&str; 4] = ["edit", "read", "glob", "grep"];
