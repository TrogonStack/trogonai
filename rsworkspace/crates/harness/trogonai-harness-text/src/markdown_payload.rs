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
pub struct SinkFailure(pub String);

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
    fn deliver(&mut self, table: TablePayload, out: &mut String) -> Result<(), SinkFailure>;
}

/// Receives a code block once its closing fence has been read.
pub trait CodeBlockCompletion {
    /// Takes the block, under the same terms as [`TableCompletion::deliver`].
    fn deliver(&mut self, block: CodeBlockPayload, out: &mut String) -> Result<(), SinkFailure>;
}

/// Receives a thematic break, which carries nothing beyond having happened.
pub trait ThematicRuleCompletion {
    /// Records the break.
    fn deliver(&mut self, out: &mut String) -> Result<(), SinkFailure>;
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
    fn register(&mut self, label: &str) -> Result<FootnoteNumber, SinkFailure>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Collector {
        tables: Vec<TablePayload>,
        blocks: Vec<CodeBlockPayload>,
        rules: usize,
    }

    impl TableCompletion for Collector {
        fn deliver(&mut self, table: TablePayload, _out: &mut String) -> Result<(), SinkFailure> {
            self.tables.push(table);
            Ok(())
        }
    }

    impl CodeBlockCompletion for Collector {
        fn deliver(&mut self, block: CodeBlockPayload, _out: &mut String) -> Result<(), SinkFailure> {
            self.blocks.push(block);
            Ok(())
        }
    }

    impl ThematicRuleCompletion for Collector {
        fn deliver(&mut self, _out: &mut String) -> Result<(), SinkFailure> {
            self.rules += 1;
            Ok(())
        }
    }

    struct Full;

    impl TableCompletion for Full {
        fn deliver(&mut self, _table: TablePayload, out: &mut String) -> Result<(), SinkFailure> {
            out.push_str("kept in place");
            Err(SinkFailure("no room".into()))
        }
    }

    #[derive(Default)]
    struct Numbering {
        seen: Vec<String>,
    }

    impl FootnoteSink for Numbering {
        fn register(&mut self, label: &str) -> Result<FootnoteNumber, SinkFailure> {
            let position = self.seen.iter().position(|known| known == label).unwrap_or_else(|| {
                self.seen.push(label.to_owned());
                self.seen.len() - 1
            });
            Ok(FootnoteNumber::new(position + 1))
        }
    }

    fn table() -> TablePayload {
        TablePayload {
            rows: vec![
                TableRow {
                    cells: vec!["name".into(), "count".into()],
                },
                TableRow {
                    cells: vec!["rows".into(), "2".into()],
                },
            ],
            alignments: vec![TableColumnAlign::Left, TableColumnAlign::Right],
            column_count: 2,
        }
    }

    #[test]
    fn a_sink_that_takes_a_table_keeps_it_whole() {
        let mut collector = Collector::default();
        let mut out = String::new();
        let mut completions = MarkdownCompletions {
            table: Some(&mut collector),
            ..MarkdownCompletions::default()
        };
        let sink = completions.table.as_deref_mut().expect("a table sink");
        sink.deliver(table(), &mut out).expect("delivered");

        assert_eq!(out, "");
        assert_eq!(collector.tables, vec![table()]);
    }

    #[test]
    fn a_sink_that_refuses_leaves_its_reason_and_the_rendering_it_wrote() {
        let mut full = Full;
        let mut out = String::new();
        let refusal = full.deliver(table(), &mut out).expect_err("refused");

        assert_eq!(refusal.to_string(), "no room");
        assert_eq!(out, "kept in place");
    }

    #[test]
    fn a_renderer_handed_nothing_has_nowhere_to_send_a_block() {
        let completions = MarkdownCompletions::default();
        assert!(completions.table.is_none());
        assert!(completions.code.is_none());
        assert!(completions.thematic_rule.is_none());
        assert_eq!(
            format!("{completions:?}"),
            "MarkdownCompletions { table: false, code: false, thematic_rule: false }"
        );
    }

    #[test]
    fn the_same_label_comes_back_with_the_same_number() {
        let mut numbering = Numbering::default();
        assert_eq!(numbering.register("why").expect("first"), FootnoteNumber::new(1));
        assert_eq!(numbering.register("how").expect("second"), FootnoteNumber::new(2));
        assert_eq!(numbering.register("why").expect("repeat"), FootnoteNumber::new(1));
        assert_eq!(FootnoteNumber::new(3).to_string(), "3");
    }

    #[test]
    fn a_code_block_without_a_language_still_has_a_body() {
        let block = CodeBlockPayload {
            language: String::new(),
            code: "one\ntwo\n".into(),
        };
        let mut collector = Collector::default();
        let mut out = String::new();
        CodeBlockCompletion::deliver(&mut collector, block.clone(), &mut out).expect("delivered");
        ThematicRuleCompletion::deliver(&mut collector, &mut out).expect("delivered");

        assert_eq!(collector.blocks, vec![block]);
        assert_eq!(collector.rules, 1);
    }
}
