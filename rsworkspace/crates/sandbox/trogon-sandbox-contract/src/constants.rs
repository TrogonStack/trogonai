use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU32;

pub(crate) const MAXIMUM_BYTES: usize = 128;
pub(crate) const DIGEST_PREFIX: &str = "sha256:";
pub(crate) const DIGEST_HASH_BYTES: usize = 64;
/// Longest Unix user or group name the wire accepts, in bytes.
pub(crate) const MAX_UNIX_NAME_LEN: usize = 32;
/// The environment variable a worker sets to a command's execution id.
pub(crate) const EXECUTION_ID_ENV: &str = "SANDBOX_EXECUTION_ID";
/// How long a command may run when its request names no timeout, in seconds.
pub(crate) const DEFAULT_COMMAND_TIMEOUT_SECONDS: u32 = 60;
/// CPU time a [`CreateSpec`](crate::CreateSpec) asks for, in seconds.
pub(crate) const CREATE_SPEC_CPU_SECONDS: NonZeroU32 = NonZeroU32::new(3600).unwrap();
/// Memory a [`CreateSpec`](crate::CreateSpec) asks for before the worker's limits apply.
pub(crate) const CREATE_SPEC_MEMORY_MIB: u32 = 512;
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

/// The NATS header a grant request carries its workload credential in.
///
/// Today the value is a JWT-SVID minted for this request, whose only audience is the broker's SPIFFE ID
/// (ADR#0098 allows a JWT-SVID across a layer-7 hop such as NATS). The name does not say JWT-SVID on purpose: a
/// WIMSE WIT-SVID with a Workload Proof Token bound to the message can replace the bearer token here without a new
/// header once those drafts settle.
pub const WORKLOAD_IDENTITY_HEADER: &str = "Trogon-Workload-Identity";
