/// The component sequences a write to must never happen unwatched.
///
/// Each of these is a file that runs code, or decides what code runs, the next
/// time something ordinary happens: a checkout, a shell, a login.
pub(super) const SENSITIVE_COMPONENTS: &[&[&str]] = &[
    &[".git", "hooks"],
    &[".git", "config"],
    &[".git", "config.worktree"],
    &[".ssh", "authorized_keys"],
    &[".ssh", "config"],
    &["Library", "LaunchAgents"],
    &["Library", "LaunchDaemons"],
    &[".config", "autostart"],
    &[".config", "fish", "config.fish"],
    &[".zshrc"],
    &[".bashrc"],
    &[".bash_profile"],
    &[".profile"],
];
