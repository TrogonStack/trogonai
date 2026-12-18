//! The launch inputs backed by open descriptors.
//!
//! Bubblewrap mounts each of them from a descriptor the worker holds, so the
//! descriptor has to be inherited by the child and the mount has to be spelled
//! the same way in the fixed layout and in a lease's argument file. One value
//! owns them all, which fixes both the argument order and the descriptor order
//! in one place.

use super::super::account_files::AccountFiles;
use super::super::guest_init::InitWiring;
use super::super::observer::ObserverWiring;
use super::super::relay::RelayWiring;

#[derive(Default)]
pub(super) struct LaunchInputs {
    /// The egress relay; its presence also puts the payload in an empty
    /// network namespace.
    pub(super) relay: Option<RelayWiring>,
    pub(super) observer: Option<ObserverWiring>,
    pub(super) init: Option<InitWiring>,
    pub(super) accounts: Option<AccountFiles>,
}

impl LaunchInputs {
    /// Mounted ahead of the workspace and of a lease's plan, so a bind over
    /// `/etc` still covers them.
    pub(super) fn account_mount_args(&self) -> Vec<String> {
        self.accounts.as_ref().map(AccountFiles::mount_args).unwrap_or_default()
    }

    /// Mounted right after `/dev`: relay, observer, guest init.
    pub(super) fn device_mount_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(relay) = &self.relay {
            args.extend(relay.mount_args());
        }
        if let Some(observer) = &self.observer {
            args.extend(observer.mount_args());
        }
        if let Some(init) = &self.init {
            args.extend(init.mount_args());
        }
        args
    }

    /// The descriptors the child inherits, in the order of the fields.
    pub(super) fn inherited_fds(&self) -> Vec<i32> {
        let mut fds = Vec::new();
        if let Some(relay) = &self.relay {
            fds.extend(relay.inherited_fds());
        }
        if let Some(observer) = &self.observer {
            fds.extend(observer.inherited_fds());
        }
        if let Some(init) = &self.init {
            fds.push(init.inherited_fd());
        }
        if let Some(accounts) = &self.accounts {
            fds.extend(accounts.inherited_fds());
        }
        fds
    }
}
