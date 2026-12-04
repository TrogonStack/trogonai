pub(crate) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// The blanks a key in a settings file may be padded with and still be read.
pub(crate) const KEY_PADDING: [char; 4] = [' ', '\t', '\r', '\n'];

/// The action a reset clears, in the spelling a file holds it in.
pub(crate) const ALLOW: &str = "allow";

/// The key every rule about what the runtime may do is filed under.
pub(crate) const PERMISSION_KEY: &str = "permission";

/// The key every per-workspace section is filed under.
pub(crate) const WORKSPACES_KEY: &str = "workspaces";

/// The key what the runtime remembers about typed prompts is filed under.
pub(crate) const PROMPT_HISTORY_KEY: &str = "prompt_history";

/// The key what the statusline shows is filed under.
pub(crate) const STATUSLINE_KEY: &str = "statusLine";

/// The key what the runtime says out loud is filed under.
pub(crate) const NOTIFICATIONS_KEY: &str = "notifications";

/// What the document as a whole is called when it is not an object.
pub(crate) const SETTINGS_FILE: &str = "the settings file";

/// The key the directories one workspace may also reach are filed under.
pub(crate) const DIRECTORIES_KEY: &str = "additional_directories";

pub(crate) const PATH_WAS_CHECKED: &str = "a saved path is valid text, checked when the change was made";

pub(crate) const JUST_INSERTED: &str = "the object was just inserted";
