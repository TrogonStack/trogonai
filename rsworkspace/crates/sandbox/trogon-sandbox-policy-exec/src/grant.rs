use std::fmt;
use std::path::PathBuf;

use trogon_sandbox_contract::{
    AllowRange, DomainPattern, DomainRuleAction, FsPathEntry, LiteralPath, MachServiceName, NetworkPolicy,
};
use trogon_sandbox_protocol::CompiledFsEntry;

use crate::constants::GUEST_WORKSPACE;
use crate::{FilesystemView, PolicyExecConfig};

/// Access a command has that no policy decision is made about while it runs, or a protection that is weaker than
/// the default.
///
/// A write under a granted root, a read outside every deny, or a connection a pass-through rule lets by is never
/// asked about, so the only place it shows is the list of grants the runtime was started with.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum Grant {
    /// The filesystem policy is disabled: every path may be read and written.
    Filesystem,
    /// The host directory `host` is mounted read-write at the guest's workspace.
    WorkspaceMount { host: PathBuf },
    /// Writing anywhere under `root`, except under the denies that lie within it.
    Write {
        root: FsPathEntry,
        except: Vec<FsPathEntry>,
    },
    /// Reading anywhere except under `except`, before any re-opened path.
    Read { except: Vec<FsPathEntry> },
    /// Every destination, with no inspection.
    Network,
    /// Connections to `domain` pass through without inspection.
    PassThrough { domain: DomainPattern },
    /// Connections to an address range, allowed by address and not by name.
    AddressRange { range: AllowRange },
    /// Opaque tunnels are let through without inspection.
    OpaqueTunnels,
    /// The command may bind local ports.
    LocalBinding,
    /// The nested sandbox runs in its weaker mode.
    WeakerNestedSandbox,
    /// The command may connect to every Unix socket.
    AllUnixSockets,
    /// The command may connect to the Unix socket at `path`.
    UnixSocket { path: LiteralPath },
    /// The command may look up the Mach service `name`.
    MachService { name: MachServiceName },
}

impl Grant {
    /// The grants `config` starts a command with, filesystem first.
    pub fn of(config: &PolicyExecConfig) -> Vec<Self> {
        let mut grants = Vec::new();
        let platform = config.configured_platform_options();
        if config.filesystem_view() == FilesystemView::Guest {
            grants.push(Self::WorkspaceMount {
                host: config.workspace_path().to_path_buf(),
            });
        }
        if platform.filesystem.disabled.is_disabled() {
            grants.push(Self::Filesystem);
        } else {
            if let Some(write) = config.fs_write_restriction() {
                let denies: Vec<(&FsPathEntry, CompiledFsEntry)> = write
                    .deny_within_allow
                    .iter()
                    .map(|deny| (deny, CompiledFsEntry::new(deny)))
                    .collect();
                grants.extend(write.roots().iter().map(|root| {
                    let covers = CompiledFsEntry::new(root);
                    Self::Write {
                        root: root.clone(),
                        except: denies
                            .iter()
                            .filter(|(_, deny)| deny.sample_path().is_some_and(|path| covers.covers(path)))
                            .map(|(deny, _)| (*deny).clone())
                            .collect(),
                    }
                }));
            }
            if let Some(read) = config.fs_read_restriction() {
                grants.push(Self::Read { except: read.deny_only });
            }
        }
        match &config.policy().network {
            NetworkPolicy::AllowAll => grants.push(Self::Network),
            NetworkPolicy::DenyAll => {}
            NetworkPolicy::UserDefined {
                rules,
                allow_ranges,
                opaque_tunnels,
                ..
            } => {
                grants.extend(
                    rules
                        .iter()
                        .filter(|rule| matches!(rule.action, DomainRuleAction::PassThrough))
                        .map(|rule| Self::PassThrough {
                            domain: rule.domain.clone(),
                        }),
                );
                grants.extend(
                    allow_ranges
                        .iter()
                        .map(|range| Self::AddressRange { range: range.clone() }),
                );
                if opaque_tunnels.is_allow() {
                    grants.push(Self::OpaqueTunnels);
                }
            }
        }
        if config.allow_local_binding() {
            grants.push(Self::LocalBinding);
        }
        if config.enable_weaker_nested_sandbox() {
            grants.push(Self::WeakerNestedSandbox);
        }
        if platform.macos.allow_all_unix_sockets.is_allowed() || platform.linux.allow_all_unix_sockets.is_allowed() {
            grants.push(Self::AllUnixSockets);
        }
        grants.extend(
            platform
                .macos
                .allow_unix_sockets
                .iter()
                .map(|path| Self::UnixSocket { path: path.clone() }),
        );
        grants.extend(
            platform
                .macos
                .allow_mach_lookup
                .iter()
                .map(|name| Self::MachService { name: name.clone() }),
        );
        grants
    }
}

fn spelled(entry: &FsPathEntry) -> &str {
    match entry {
        FsPathEntry::Literal { path, .. } => path.as_str(),
        FsPathEntry::Glob { pattern } => pattern.as_str(),
    }
}

fn listed(entries: &[FsPathEntry]) -> String {
    entries.iter().map(spelled).collect::<Vec<_>>().join(", ")
}

impl fmt::Display for Grant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Filesystem => formatter.write_str("filesystem: every path, the filesystem policy is disabled"),
            Self::WorkspaceMount { host } => {
                write!(formatter, "mount: {} at {GUEST_WORKSPACE}, read-write", host.display())
            }
            Self::Write { root, except } if except.is_empty() => write!(formatter, "write: {}", spelled(root)),
            Self::Write { root, except } => {
                write!(formatter, "write: {} except {}", spelled(root), listed(except))
            }
            Self::Read { except } if except.is_empty() => formatter.write_str("read: every path"),
            Self::Read { except } => write!(formatter, "read: every path except {}", listed(except)),
            Self::Network => formatter.write_str("network: every destination, not inspected"),
            Self::PassThrough { domain } => write!(formatter, "network: {domain}, not inspected"),
            Self::AddressRange { range } => write!(formatter, "network: {range}, by address"),
            Self::OpaqueTunnels => formatter.write_str("network: opaque tunnels, not inspected"),
            Self::LocalBinding => formatter.write_str("weakened: may bind local ports"),
            Self::WeakerNestedSandbox => formatter.write_str("weakened: the nested sandbox runs in its weaker mode"),
            Self::AllUnixSockets => formatter.write_str("weakened: every Unix socket"),
            Self::UnixSocket { path } => write!(formatter, "weakened: Unix socket {path}"),
            Self::MachService { name } => write!(formatter, "weakened: Mach service {name}"),
        }
    }
}

#[cfg(test)]
mod tests;
