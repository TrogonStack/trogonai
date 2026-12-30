//! JetStream persistence for team multicast channel histories.
//!
//! Recovery subjects reuse the protected `TEAM_CHANNEL` stream with project token
//! `r{project_hex}` so they never collide with ordinary hex subjects or discovery.

mod config;
mod error;
mod profile;
mod store;
mod subjects;

pub use config::ChannelStoreConfig;
pub use error::ChannelStoreError;
pub use store::{ChannelJetStreamStore, ChannelListError, ChannelReadError, VisibleChannelPage};
pub use subjects::ChannelSubjectError;
