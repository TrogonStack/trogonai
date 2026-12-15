mod automation;
mod constants;
mod content;
mod executor;
mod ids;
mod payload;
mod translator;
mod types;

pub use crate::github_automation::GitHubAutomationInbound;
pub use executor::GitHubCommandExecutor;
pub use translator::GitHubTranslator;
pub use types::{
    GitHubActor, GitHubChange, GitHubChangeAction, GitHubCommand, GitHubImport, GitHubLink, GitHubLinkTarget,
    GitHubTarget, GitHubVersion,
};

#[cfg(test)]
mod tests;
