//! The OSC 8 links cells belong to, and how a grid keeps their pool bounded.

use super::Grid;
use super::style::Style;

pub(crate) use crate::engine::constants::HYPERLINK_COMPACT_INTERVAL;

/// One OSC 8 link: its target and the exact parameters that give it an
/// identity, so two `id=` values on the same URI stay two links.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HyperlinkResource {
    uri: Vec<u8>,
    params: Vec<u8>,
}

impl HyperlinkResource {
    /// A link to this URI opened with these parameters.
    #[must_use]
    pub const fn new(uri: Vec<u8>, params: Vec<u8>) -> Self {
        Self { uri, params }
    }

    /// The target the link opens.
    #[must_use]
    pub fn uri(&self) -> &[u8] {
        &self.uri
    }

    /// The OSC 8 parameters the link was opened with, such as `id=trogonai-1`.
    #[must_use]
    pub fn params(&self) -> &[u8] {
        &self.params
    }

    /// Whether this is the link an open with this URI and these parameters
    /// names.
    #[must_use]
    pub fn matches(&self, uri: &[u8], params: &[u8]) -> bool {
        self.uri == uri && self.params == params
    }

    /// The bytes this link costs the pool.
    #[must_use]
    pub const fn byte_len(&self) -> usize {
        self.uri.len() + self.params.len()
    }
}

impl Grid {
    /// The link a [`Style::hyperlink_id`] names, or `None` for the sentinel
    /// "no hyperlink" id.
    #[must_use]
    pub fn hyperlink(&self, id: u32) -> Option<&HyperlinkResource> {
        let index = usize::try_from(id.checked_sub(1)?).ok()?;
        self.hyperlink_pool.get(index)
    }

    /// The URL a [`Style::hyperlink_id`] names, or `None` for the sentinel
    /// "no hyperlink" id.
    #[must_use]
    pub fn hyperlink_url(&self, id: u32) -> Option<&[u8]> {
        self.hyperlink(id).map(HyperlinkResource::uri)
    }

    /// The OSC 8 parameters a [`Style::hyperlink_id`] was opened with, or
    /// `None` for the sentinel "no hyperlink" id.
    #[must_use]
    pub fn hyperlink_params(&self, id: u32) -> Option<&[u8]> {
        self.hyperlink(id).map(HyperlinkResource::params)
    }

    /// How many links the pool holds.
    #[must_use]
    pub fn hyperlink_count(&self) -> usize {
        self.hyperlink_pool.len()
    }

    /// Drops every link no cell, active style, or remembered cursor on either
    /// screen still names, renumbering the ones that remain.
    pub(crate) fn compact_hyperlink_pool(&mut self) {
        self.last_column_write = self.current_last_column_write();
        let mut referenced = vec![false; self.hyperlink_pool.len() + 1];
        self.for_each_style(|style| {
            if let Some(slot) = referenced.get_mut(style.hyperlink_id as usize) {
                *slot = true;
            }
        });
        referenced[0] = false;
        if referenced.iter().filter(|live| **live).count() == self.hyperlink_pool.len() {
            return;
        }

        let mut remap = vec![0u32; referenced.len()];
        let mut retained = Vec::new();
        let mut retained_bytes = 0;
        for (index, link) in core::mem::take(&mut self.hyperlink_pool).into_iter().enumerate() {
            if !referenced[index + 1] {
                continue;
            }
            retained_bytes += link.byte_len();
            retained.push(link);
            remap[index + 1] = u32::try_from(retained.len()).unwrap_or(u32::MAX);
        }
        self.hyperlink_pool = retained;
        self.hyperlink_pool_bytes = retained_bytes;
        self.for_each_style(|style| {
            style.hyperlink_id = remap.get(style.hyperlink_id as usize).copied().unwrap_or(0);
        });
    }

    /// Visits every style that may name a link: each cell, the cells a
    /// last-column character replaced, the active style,
    /// and the remembered cursor, on the live screen and the one 1049 put
    /// aside.
    fn for_each_style(&mut self, mut visit: impl FnMut(&mut Style)) {
        for cell in &mut self.cells {
            visit(&mut cell.style);
        }
        if let Some(write) = self.last_column_write.as_mut() {
            for cell in &mut write.replaced {
                visit(&mut cell.style);
            }
        }
        visit(&mut self.current_style);
        if let Some(cursor) = self.saved_cursor.as_mut() {
            visit(&mut cursor.style);
        }
        if let Some(saved) = self.saved_normal_screen.as_mut() {
            for cell in &mut saved.cells {
                visit(&mut cell.style);
            }
            visit(&mut saved.current_style);
            if let Some(cursor) = saved.saved_cursor.as_mut() {
                visit(&mut cursor.style);
            }
        }
    }
}

#[cfg(test)]
mod tests;
