//! Property oracles shared by the fuzz targets and the seed replay tests.

#[cfg(feature = "protocol-hosts")]
pub mod acp_frames;
pub mod chat_completions_stream;
pub mod command_classification;
pub mod command_lex;
mod command_text;
pub mod gateway_stream;
mod generated;
pub mod lsp_frame;
pub mod markdown_inline;
pub mod markdown_stream;
pub mod mcp_wire;
mod provider_turn;
pub mod terminal_grid;
#[cfg(feature = "protocol-hosts")]
pub mod url_policy;

#[cfg(test)]
mod seeds;
