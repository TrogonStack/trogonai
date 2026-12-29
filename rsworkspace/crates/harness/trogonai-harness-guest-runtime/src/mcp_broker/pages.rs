//! Following one server's tool catalogue without following it forever.

use std::collections::BTreeSet;

use trogonai_harness_mcp::features::tools::Limits;
use trogonai_harness_mcp::runtime::RuntimeError;

/// How much of one tool catalogue has been read, held to the native bounds.
#[derive(Default)]
pub(super) struct ToolPages {
    pages: usize,
    tools: usize,
    cursors: BTreeSet<String>,
}

impl ToolPages {
    /// Charges a page of `tools` tools, and accepts the cursor of the page
    /// after it, or `None` after the last one.
    pub(super) fn turn(&mut self, tools: usize, next: Option<String>) -> Result<Option<String>, RuntimeError> {
        let limits = Limits::default();
        self.pages += 1;
        self.tools = self.tools.saturating_add(tools);
        if self.tools > limits.max_tools {
            return Err(RuntimeError::failed("MCP tool catalogue is too large"));
        }
        let Some(cursor) = next else {
            return Ok(None);
        };
        if self.pages >= limits.max_pages || cursor.len() > limits.max_cursor_bytes {
            return Err(RuntimeError::failed("MCP tool catalogue is too large"));
        }
        if !self.cursors.insert(cursor.clone()) {
            return Err(RuntimeError::failed("MCP tool catalogue repeated a page"));
        }
        Ok(Some(cursor))
    }
}
