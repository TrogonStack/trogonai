//! The non-interactive command surface: parsing the global launch arguments
//! and subcommands, dispatching each subcommand, and the writers and loaders
//! the subcommands share.

pub(crate) mod completion;
pub mod config;
pub(crate) mod lsp_dispatch;
pub mod mcp_dispatch;
pub mod mcp_writers;
pub mod parse;
pub mod provider_activation;
pub mod run;
pub mod support;
#[cfg(test)]
pub(crate) mod test_config;
