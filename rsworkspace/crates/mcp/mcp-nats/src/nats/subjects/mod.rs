pub mod client;
pub mod markers;
pub mod methods;
pub mod permissions;
mod principal_peer;
mod principal_reply_inbox;
pub mod server;
pub mod subscriptions;

pub use methods::{McpRole, PeerSubject, method_from_suffix, method_suffix};
pub use permissions::{
    CallerClientSubscribeSubject, CallerGrantSubjectError, CallerInboxPrefix, CallerInboxSubscribeSubject,
    CallerServerPublishSubject,
};
pub use principal_peer::{PrincipalPeerSubject, PrincipalPeerSubjectError};
pub use principal_reply_inbox::{PrincipalReplyInbox, PrincipalReplyInboxError};

#[cfg(test)]
pub use methods::METHOD_TABLE;

#[cfg(test)]
mod conformance_tests;
#[cfg(test)]
mod tests;
