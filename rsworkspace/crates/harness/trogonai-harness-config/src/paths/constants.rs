/// What a workspace's own settings file is called.
///
/// Named at the root of the workspace rather than inside a directory, because
/// it is checked into the repository it configures and a person editing it
/// should find it where they are already looking.
pub const WORKSPACE_SETTINGS_FILE: &str = ".trogonai-agent.json";
