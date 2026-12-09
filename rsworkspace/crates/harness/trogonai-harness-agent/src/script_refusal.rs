//! A call a code-mode program made that was refused for what it asked.

use trogonai_harness_types::hash::ContentHasher;

use crate::tool_admission::{ArgumentShape, top_level_argument_shape};

/// A call inside `mcp_run_script` refused for what it asked (arguments its
/// tool rejected, or a tool the program cannot call), remembered by the
/// tool's name and the shape of its arguments.
///
/// The shape rather than the values: a program that sends the same wrong
/// fields with different contents is making the same mistake, the same way
/// [`crate::tool_admission::repeated_dynamic_mcp_failure`] judges the model's
/// own calls and a program's calls within one run. Only a digest is kept, because the turn remembers it for its
/// whole length and the model can write arbitrarily long arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptRefusal {
    digest: [u8; 32],
}

impl ScriptRefusal {
    /// A refusal of a call to `tool` with `arguments_json`.
    ///
    /// The digest covers the tool's name and the arguments'
    /// [`top_level_argument_shape`]. Every part is length-prefixed so no two
    /// shapes spell the same bytes, and the first part is a tag so no digest of
    /// a terminal correction can stand for one.
    #[must_use]
    pub fn new(tool: &str, arguments_json: &str) -> Self {
        let mut hasher = ContentHasher::new();
        let mut part = |bytes: &[u8]| {
            hasher.update(&u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
            hasher.update(bytes);
        };
        part(b"script_refusal");
        part(tool.as_bytes());
        match top_level_argument_shape(arguments_json) {
            ArgumentShape::Unreadable => part(b"unreadable"),
            ArgumentShape::Value(kind) => part(kind.as_bytes()),
            ArgumentShape::Object(fields) => {
                part(b"object");
                for (name, kind) in &fields {
                    part(name.as_bytes());
                    part(kind.as_bytes());
                }
            }
        }
        Self {
            digest: *hasher.finish().as_bytes(),
        }
    }

    /// What the refusal is remembered as.
    pub(crate) const fn digest(&self) -> [u8; 32] {
        self.digest
    }
}

#[cfg(test)]
mod tests;
