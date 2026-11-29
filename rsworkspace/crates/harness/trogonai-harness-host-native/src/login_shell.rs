//! The login shell the password database records for this account.
//!
//! The rest of it is pure and lives in `trogonai-harness-permissions`, which takes the answer produced here and never asks for it.
//!
//! The same record is what each platform's own password-database program prints, so the lookup goes through the [`ProcessSpawn`] seam that [`crate::keychain`] already answers its own `getpwuid_r` with.
//!
//! The question is asked by user id and not by name, because that is what
//! `getpwuid` asks. A name lookup would answer for whoever the environment
//! claims this process is, and the two differ exactly when it matters.

use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_host::{Command, ProcessSpawn};

use crate::secrets::trim_line_endings;

mod constants;
use constants::{
    DIRECTORY_PROGRAM, GETENT_PROGRAM, ID_PROGRAM, LOOKUP_TIMEOUT, MAX_LOGIN_SHELL_BYTES, MAX_UID_DIGITS,
    PASSWD_SHELL_FIELD, SHELL_FIELD,
};

/// A numeric user id, as the platform spells it.
///
/// A type of its own because it is spliced into an argument vector. Only digits
/// get that far, so a machine that answered with something other than a number
/// cannot turn its answer into an argument.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Uid(String);

impl Uid {
    /// The identity `text` names, when it names one.
    fn parse(text: &str) -> Option<Self> {
        if text.is_empty() || text.len() > MAX_UID_DIGITS {
            return None;
        }
        if !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        Some(Self(text.to_owned()))
    }

    /// The digits, for the command line they are going onto.
    fn as_str(&self) -> &str {
        &self.0
    }
}

/// Which program reads the password database here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasswordDatabase {
    /// macOS, where the record comes back as labelled lines.
    DirectoryService,
    /// Every other Unix, where the record comes back as one `passwd` line.
    NameServiceSwitch,
}

impl PasswordDatabase {
    /// The one this build runs against.
    const fn of_host() -> Self {
        if cfg!(target_os = "macos") {
            Self::DirectoryService
        } else {
            Self::NameServiceSwitch
        }
    }

    /// The command that prints the record for `uid`.
    fn query(self, uid: &Uid) -> Command {
        match self {
            Self::DirectoryService => Command::new(DIRECTORY_PROGRAM)
                .arg("-q")
                .arg("user")
                .arg("-a")
                .arg("uid")
                .arg(uid.as_str()),
            Self::NameServiceSwitch => Command::new(GETENT_PROGRAM).arg("passwd").arg(uid.as_str()),
        }
        .timeout(LOOKUP_TIMEOUT)
    }

    /// The shell inside a record this program printed.
    fn shell_in(self, record: &str) -> Option<&str> {
        match self {
            Self::DirectoryService => record.lines().find_map(|line| line.strip_prefix(SHELL_FIELD)),
            Self::NameServiceSwitch => record.lines().next()?.split(':').nth(PASSWD_SHELL_FIELD),
        }
    }
}

/// The login shell of whoever is running this process.
#[derive(Clone)]
pub struct LoginShellLookup {
    /// The seam every question here is asked through.
    spawn: Arc<dyn ProcessSpawn>,
    /// The program that answers them on this platform.
    database: PasswordDatabase,
}

impl LoginShellLookup {
    /// A lookup against this platform's password database.
    #[must_use]
    pub fn new(spawn: Arc<dyn ProcessSpawn>) -> Self {
        Self {
            spawn,
            database: PasswordDatabase::of_host(),
        }
    }

    /// The shell the database records for this account.
    ///
    /// `None` when the machine could not be asked, when it recorded no shell, or when what it recorded is longer than a caller can hold.
    pub async fn configured(&self) -> Option<PathBuf> {
        let uid = self.uid().await?;
        let answer = self.spawn.run(self.database.query(&uid)).await.ok()?;
        if !answer.status.is_success() {
            return None;
        }
        let record = std::str::from_utf8(&answer.stdout).ok()?;
        let shell = self.database.shell_in(record)?.trim();
        if shell.is_empty() || shell.len() > MAX_LOGIN_SHELL_BYTES {
            return None;
        }
        Some(PathBuf::from(shell))
    }

    /// The identity this process is running as.
    async fn uid(&self) -> Option<Uid> {
        let asked = Command::new(ID_PROGRAM).arg("-u").timeout(LOOKUP_TIMEOUT);
        let answer = self.spawn.run(asked).await.ok()?;
        if !answer.status.is_success() {
            return None;
        }
        let printed = std::str::from_utf8(trim_line_endings(&answer.stdout)).ok()?;
        Uid::parse(printed)
    }
}

#[cfg(test)]
mod tests;
