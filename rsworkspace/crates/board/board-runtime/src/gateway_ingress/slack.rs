//! Slack source for gateway ingress.
//!
//! The translator accepts only Slack Events API messages and reactions. The
//! executor writes through the generic connector import/change paths.

mod config;
mod constants;
mod content;
mod executor;
mod payload;
mod translator;

#[cfg(test)]
mod tests;

pub use config::{SlackConfigError, SlackSourceConfig, SlackTeamConfig};
pub use content::SlackLink;
pub use executor::{SlackExecutor, SourceRevisions};
pub use translator::{SlackActor, SlackChangeCommand, SlackCommand, SlackPostCommand, SlackTranslator};
