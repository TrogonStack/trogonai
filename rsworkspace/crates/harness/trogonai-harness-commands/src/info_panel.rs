//! What a read-only footer panel says, before anyone decides how wide it is.

/// A titled list of labelled facts shown in the footer until dismissed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoPanel {
    title: String,
    rows: Vec<InfoPanelRow>,
}

/// One labelled fact: a single value, or a list of lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoPanelRow {
    label: String,
    lines: Vec<String>,
    bulleted: bool,
}

impl InfoPanel {
    /// A panel with a title and its rows, in the order they are shown.
    #[must_use]
    pub fn new(title: impl Into<String>, rows: Vec<InfoPanelRow>) -> Self {
        Self {
            title: title.into(),
            rows,
        }
    }

    /// What the panel is called.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The facts, in the order they are shown.
    #[must_use]
    pub fn rows(&self) -> &[InfoPanelRow] {
        &self.rows
    }
}

impl InfoPanelRow {
    /// A fact whose value reads as prose, wrapped to the panel.
    #[must_use]
    pub fn text(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            lines: vec![value.into()],
            bulleted: false,
        }
    }

    /// A fact that is a list; an empty list reads as `none`.
    #[must_use]
    pub fn bullets(label: impl Into<String>, items: Vec<String>) -> Self {
        if items.is_empty() {
            return Self::text(label, "none");
        }
        Self {
            label: label.into(),
            lines: items,
            bulleted: true,
        }
    }

    /// What the fact is called.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The value, or the list items.
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Whether each line is a list item.
    #[must_use]
    pub const fn is_bulleted(&self) -> bool {
        self.bulleted
    }
}

#[cfg(test)]
mod tests;
