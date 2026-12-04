use std::net::{Ipv4Addr, SocketAddrV4};

pub(crate) const MAXIMUM_BYTES: usize = 128;
pub(crate) const DIGEST_PREFIX: &str = "sha256:";
pub(crate) const DIGEST_HASH_BYTES: usize = 64;
/// Longest Unix user or group name the wire accepts, in bytes.
pub(crate) const MAX_UNIX_NAME_LEN: usize = 32;
/// The environment variable a worker sets to a command's execution id.
pub(crate) const EXECUTION_ID_ENV: &str = "SANDBOX_EXECUTION_ID";
/// How long a command may run when its request names no timeout, in seconds.
pub(crate) const DEFAULT_COMMAND_TIMEOUT_SECONDS: u32 = 60;
/// UTF-16 code units the glob dialect treats specially.
pub(crate) const GLOB_DASH: u16 = b'-' as u16;
pub(crate) const GLOB_STAR: u16 = b'*' as u16;
pub(crate) const GLOB_OPEN: u16 = b'[' as u16;
pub(crate) const GLOB_CLOSE: u16 = b']' as u16;
pub(crate) const GLOB_QUESTION: u16 = b'?' as u16;

/// Guest-visible address of the Darwin model relay.
pub const DARWIN_MODEL_RELAY_ENDPOINT: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 8180);
/// Guest-visible address of the Darwin Git fetch relay.
pub const DARWIN_GIT_FETCH_ENDPOINT: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 8181);
/// Guest-visible address of the Darwin Git push relay.
pub const DARWIN_GIT_PUSH_ENDPOINT: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 8182);

/// Most destinations a [`LeaseActivity`](crate::LeaseActivity) lists.
pub const MAX_ACTIVITY_DESTINATIONS: usize = 32;
/// Most secret binding names one [`DestinationActivity`](crate::DestinationActivity) lists.
pub const MAX_ACTIVITY_BINDINGS: usize = 8;
/// Longest [`HoldId`](crate::HoldId), in bytes.
pub(crate) const MAX_HOLD_ID_BYTES: usize = 64;
