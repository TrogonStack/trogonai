use std::time::Duration;

/// The program that names the numeric identity of this process.
pub(super) const ID_PROGRAM: &str = "/usr/bin/id";

/// The macOS front end to the password database.
pub(super) const DIRECTORY_PROGRAM: &str = "/usr/bin/dscacheutil";

/// The name service switch front end every other Unix ships.
pub(super) const GETENT_PROGRAM: &str = "/usr/bin/getent";

/// The line of a Directory Service record that holds the shell.
pub(super) const SHELL_FIELD: &str = "shell:";

/// Where the shell sits in a colon-separated `passwd` record.
pub(super) const PASSWD_SHELL_FIELD: usize = 6;

/// How long either lookup is given before it is ended.
///
/// Both read a local database, so a call that has not answered in this long is
/// a call that is not going to.
pub(super) const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest login shell path that counts as an answer.
pub(super) const MAX_LOGIN_SHELL_BYTES: usize = 4096;

/// The most digits a user id can have and still be one.
pub(super) const MAX_UID_DIGITS: usize = 20;
