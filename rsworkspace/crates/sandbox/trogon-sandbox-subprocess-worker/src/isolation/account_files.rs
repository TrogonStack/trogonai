//! The account database a bubblewrap sandbox reads its own identity from.
//!
//! The fixed guest layout mounts no `/etc`, so a payload that asks the password
//! database who it is (`getent passwd $(id -u)`, a login shell lookup, `ssh`,
//! `git`) finds nothing. The host's `/etc/passwd` and `/etc/group` are not bound
//! in, because they would show the payload every account on the host. Instead
//! the sandbox gets one generated record for the identity it runs as, the way
//! a container image carries the entry for its own user.
//!
//! The records are mounted before any lease bind, so a lease that brings its own
//! `/etc` or `/etc/passwd` still wins. They do not go through the fs policy's
//! mount plan, so each is left out when the policy denies reading its path: a
//! `deny_read` of `/etc/passwd`, or of `/etc` above it, hides the record like
//! any other file (#2854).

use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;

use trogon_sandbox_contract::{FsPolicy, LiteralPath};
use trogon_sandbox_protocol::{FsAccess, FsPolicyEvaluator};

use super::constants::{ACCOUNT_NAME, FALLBACK_HOME, GROUP_PATH, LOGIN_SHELL, PASSWD_PATH, ROOT_ACCOUNT_NAME};
use super::memfd::memfd_with_bytes;

/// The generated `/etc/passwd` and `/etc/group`, held open until bubblewrap has read them.
/// A record the fs policy hides from reads is absent.
pub(super) struct AccountFiles {
    passwd: Option<OwnedFd>,
    group: Option<OwnedFd>,
}

impl AccountFiles {
    /// Records for `uid` and `gid`, whose home is `home`.
    pub(super) fn open(uid: u32, gid: u32, home: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            passwd: Some(memfd_with_bytes(
                c"sandbox-passwd",
                passwd_record(uid, gid, home, LOGIN_SHELL).as_bytes(),
            )?),
            group: Some(memfd_with_bytes(c"sandbox-group", group_record(uid, gid).as_bytes())?),
        })
    }

    /// Drops the records `policy` denies reading. A path that is not a valid
    /// literal counts as denied.
    pub(super) fn readable_under(mut self, policy: &FsPolicy) -> Self {
        let evaluator = FsPolicyEvaluator::new(policy);
        let readable =
            |path: &str| LiteralPath::new(path).is_ok_and(|path| evaluator.read_access(&path) == FsAccess::Allowed);
        if !readable(PASSWD_PATH) {
            self.passwd = None;
        }
        if !readable(GROUP_PATH) {
            self.group = None;
        }
        self
    }

    pub(super) fn mount_args(&self) -> Vec<String> {
        [(&self.passwd, PASSWD_PATH), (&self.group, GROUP_PATH)]
            .into_iter()
            .filter_map(|(fd, dest)| Some((fd.as_ref()?, dest)))
            .flat_map(|(fd, dest)| {
                [
                    "--ro-bind-data".to_string(),
                    fd.as_raw_fd().to_string(),
                    dest.to_string(),
                ]
            })
            .collect()
    }

    pub(super) fn inherited_fds(&self) -> Vec<i32> {
        [&self.passwd, &self.group]
            .into_iter()
            .flatten()
            .map(AsRawFd::as_raw_fd)
            .collect()
    }
}

/// The name the record gives `uid`.
fn account_name(uid: u32) -> &'static str {
    if uid == 0 { ROOT_ACCOUNT_NAME } else { ACCOUNT_NAME }
}

/// One `passwd` line. A home that would break the colon-separated format is
/// replaced, since a record that parses wrong names the wrong shell.
pub(super) fn passwd_record(uid: u32, gid: u32, home: &Path, shell: &str) -> String {
    let home = home
        .to_str()
        .filter(|home| home.starts_with('/') && !home.contains([':', '\n']))
        .unwrap_or(FALLBACK_HOME);
    format!("{}:x:{uid}:{gid}::{home}:{shell}\n", account_name(uid))
}

/// One `group` line for the primary group.
pub(super) fn group_record(uid: u32, gid: u32) -> String {
    format!("{}:x:{gid}:\n", account_name(uid))
}

#[cfg(test)]
mod tests;
