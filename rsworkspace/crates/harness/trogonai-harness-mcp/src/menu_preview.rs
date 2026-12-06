//! What the MCP menu shows for a selected tool, resource, or prompt, and the
//! bytes it would insert into the composer.

use trogonai_harness_text::ProseDisplay;
use trogonai_harness_text::boundary::prefix_by_bytes;

use crate::features::common::{ResourceContent, ResourceData};
use crate::features::prompts::Message;

mod constants;
pub use constants::MAX_MENU_PREVIEW_BYTES;
use constants::{BLOB_PLACEHOLDER, PART_SEPARATOR};

/// Which kind of catalog entry a preview describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PreviewSource {
    /// A tool's input schema.
    ToolSchema,
    /// A resource's contents.
    Resource,
    /// A prompt's expanded messages.
    Prompt,
}

impl PreviewSource {
    /// The line that tells the reader whose words follow.
    #[must_use]
    pub const fn heading(self) -> &'static str {
        match self {
            Self::ToolSchema => "MCP tool schema · untrusted metadata\n\n",
            Self::Resource => "MCP resource · untrusted content\n\n",
            Self::Prompt => "MCP prompt · untrusted content\n\n",
        }
    }
}

/// A preview of one catalog entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuPreview {
    display: String,
    insert: String,
}

impl MenuPreview {
    /// A preview of `raw` content from `source`, bounded to
    /// [`MAX_MENU_PREVIEW_BYTES`].
    #[must_use]
    pub fn new(source: PreviewSource, raw: &str) -> Self {
        let insert = prefix_by_bytes(raw, MAX_MENU_PREVIEW_BYTES).to_owned();
        let body = ProseDisplay::encode(&insert, MAX_MENU_PREVIEW_BYTES);
        Self {
            display: format!("{}{}", source.heading(), body.as_str()),
            insert,
        }
    }

    /// A preview of a tool's input schema as the server described it.
    #[must_use]
    pub fn of_tool_schema(schema_json: &str) -> Self {
        Self::new(PreviewSource::ToolSchema, schema_json)
    }

    /// A preview of a resource read, with binary parts named rather than
    /// shown.
    #[must_use]
    pub fn of_resource(contents: &[ResourceContent]) -> Self {
        let parts: Vec<&str> = contents
            .iter()
            .map(|content| match &content.data {
                ResourceData::Text(text) => text.as_str(),
                ResourceData::Blob(_) => BLOB_PLACEHOLDER,
            })
            .collect();
        Self::new(PreviewSource::Resource, &parts.join(PART_SEPARATOR))
    }

    /// A preview of a prompt's messages, each led by who it is attributed to.
    #[must_use]
    pub fn of_prompt(messages: &[Message]) -> Self {
        let parts: Vec<String> = messages
            .iter()
            .map(|message| format!("{}: {}", message.role.label(), message.content_json))
            .collect();
        Self::new(PreviewSource::Prompt, &parts.join(PART_SEPARATOR))
    }

    /// The heading and the content on one terminal-safe line.
    #[must_use]
    pub fn display(&self) -> &str {
        &self.display
    }

    /// The server's content as it would go into the composer.
    #[must_use]
    pub fn insert(&self) -> &str {
        &self.insert
    }
}
