/// `COMSPEC` is the Windows answer to `SHELL`, and it is second because a machine with both is
/// a Unix shell running under a Windows environment block, where `SHELL` is the one that will
/// actually run a command.
pub(super) const SHELL_VARIABLES: [&str; 2] = ["SHELL", "COMSPEC"];

/// The variable that names the user's home directory.
pub(super) const HOME_VARIABLE: &str = "HOME";

/// The Windows answer to `HOME`, asked second for the same reason as `COMSPEC`.
pub(super) const USER_PROFILE_VARIABLE: &str = "USERPROFILE";
