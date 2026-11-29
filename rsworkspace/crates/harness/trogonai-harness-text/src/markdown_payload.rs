//! The finished blocks a markdown renderer hands back, and who it hands them to.

use std::fmt;

/// Which way a table column's cells sit in their width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableColumnAlign {
    /// Flush left, which is what a column gets when its separator says nothing.
    #[default]
    Left,
    /// Flush right.
    Right,
    /// Centred.
    Center,
}

/// One row of a table, already stripped of its pipes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TableRow {
    /// The row's cells, in column order.
    pub cells: Vec<String>,
}

/// A table, complete.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TablePayload {
    /// Every row, header first.
    pub rows: Vec<TableRow>,
    /// One alignment per column.
    pub alignments: Vec<TableColumnAlign>,
    /// How many columns the table has, which is not always how many cells a
    /// given row turned out to hold.
    pub column_count: usize,
}

/// A fenced code block, complete.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CodeBlockPayload {
    /// The language written on the opening fence, empty when it carried none.
    pub language: String,
    /// The block's body, without either fence.
    pub code: String,
}

/// Why a finished block could not be handed over.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SinkFailureError(pub String);

/// The number shown at a footnote reference.
///
/// A footnote has both a position in the order it was first seen and a number
/// shown to the reader, and the two only agree until a footnote is referenced
/// twice. Naming the second one keeps it from being passed where the first
/// belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FootnoteNumber(usize);

impl FootnoteNumber {
    /// Names a number.
    #[must_use]
    pub const fn new(number: usize) -> Self {
        Self(number)
    }

    /// The number itself.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

impl fmt::Display for FootnoteNumber {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// Receives a table once its last row has been read.
pub trait TableCompletion {
    /// Takes the table. `out` is the rendering the table came out of, so a sink
    /// that declines to collect the table can still write it there.
    fn deliver(&mut self, table: TablePayload, out: &mut String) -> Result<(), SinkFailureError>;
}

/// Receives a code block once its closing fence has been read.
pub trait CodeBlockCompletion {
    /// Takes the block, under the same terms as [`TableCompletion::deliver`].
    fn deliver(&mut self, block: CodeBlockPayload, out: &mut String) -> Result<(), SinkFailureError>;
}

/// Receives a thematic break, which carries nothing beyond having happened.
pub trait ThematicRuleCompletion {
    /// Records the break.
    fn deliver(&mut self, out: &mut String) -> Result<(), SinkFailureError>;
}

/// Where a renderer sends the blocks it cannot draw inline.
///
/// Each is optional, and a renderer handed none of them draws every block into
/// its output instead.
#[derive(Default)]
pub struct MarkdownCompletions<'a> {
    /// Where finished tables go.
    pub table: Option<&'a mut dyn TableCompletion>,
    /// Where finished code blocks go.
    pub code: Option<&'a mut dyn CodeBlockCompletion>,
    /// Where thematic breaks go.
    pub thematic_rule: Option<&'a mut dyn ThematicRuleCompletion>,
}

impl fmt::Debug for MarkdownCompletions<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MarkdownCompletions")
            .field("table", &self.table.is_some())
            .field("code", &self.code.is_some())
            .field("thematic_rule", &self.thematic_rule.is_some())
            .finish()
    }
}

/// Numbers footnote references as the renderer meets them.
pub trait FootnoteSink {
    /// Answers with the number to print for `label`, which is the same number
    /// every time the same label comes back.
    fn register(&mut self, label: &str) -> Result<FootnoteNumber, SinkFailureError>;
}

#[cfg(test)]
mod tests;
