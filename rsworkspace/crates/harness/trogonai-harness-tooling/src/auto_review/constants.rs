/// The component sequences a write to must never happen unwatched.
///
/// Each of these is a file that runs code, or decides what code runs, the next
/// time something ordinary happens: a checkout, a shell, a login. Anything
/// under a `.git` component is already sensitive before this list is read.
pub(super) const SENSITIVE_COMPONENTS: &[&[&str]] = &[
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
