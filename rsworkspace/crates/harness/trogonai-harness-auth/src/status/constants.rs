#[cfg(target_os = "macos")]
pub(super) const SELECTED_STORED_KEY_UNREADABLE_CLI: &str = concat!(
    "The selected stored API key could not be read from macOS Keychain. ",
    "Start trogonai and open /provider to choose an available credential; no other credential was selected."
);

#[cfg(not(target_os = "macos"))]
pub(super) const SELECTED_STORED_KEY_UNREADABLE_CLI: &str = concat!(
    "The selected stored API key could not be read from profile file. ",
    "Start trogonai and open /provider to choose an available credential; no other credential was selected."
);

#[cfg(target_os = "macos")]
pub(super) const SELECTED_STORED_KEY_UNREADABLE_INTERACTIVE: &str = concat!(
    "The selected stored API key could not be read from macOS Keychain. ",
    "Run /provider to choose an available credential; no other credential was selected."
);

#[cfg(not(target_os = "macos"))]
pub(super) const SELECTED_STORED_KEY_UNREADABLE_INTERACTIVE: &str = concat!(
    "The selected stored API key could not be read from profile file. ",
    "Run /provider to choose an available credential; no other credential was selected."
);

pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// What a person is told when no source answered.
pub const MISSING_SOURCE_LABEL: &str = "missing";
