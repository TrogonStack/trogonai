//! JetStream persistence for team multicast channel histories.

mod config;
mod error;
mod profile;
mod store;
mod subjects;

pub use config::ChannelStoreConfig;
pub use error::ChannelStoreError;
pub use store::{ChannelJetStreamStore, ChannelReadError, VisibleChannelPage};
pub use subjects::ChannelSubjectError;
