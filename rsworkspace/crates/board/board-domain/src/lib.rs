#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Aggregates for the agent coordination board.

pub mod artifact;
pub mod board;
pub mod conversation;
pub mod emoji;
pub mod filter;
pub mod issue;
pub mod issue_book;
pub mod issue_catalog;
pub mod issue_form;
pub mod issue_relationships;
pub mod issue_status;
pub mod pull_watcher;
pub mod reservation;
pub mod schedule;
pub mod schema_registry;
pub mod task;
pub mod task_completion;
pub mod tenant_definitions;
pub mod thread;
pub mod watcher;
pub mod watcher_dead_letter;

mod assignments;
pub use assignments::Assignments;
mod board_error;
mod channel_path;
mod channel_pattern;
mod connector_key;
mod connector_source_binding;
mod connector_source_change;
mod constants;
mod external_channel;
pub use connector_key::{ConnectorKey, ConnectorKeyError};
pub use connector_source_binding::ConnectorSourceBinding;
pub use connector_source_change::ConnectorSourceChange;
pub use external_channel::{ExternalChannel, ExternalChannelError};
mod event_filter;
mod field_value;
mod github_identity;
mod option_definition;
mod permission;
mod principal;
mod principal_id;
mod principal_proto;
mod thread_error;
mod watcher_error;
