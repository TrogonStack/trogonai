use super::*;

#[derive(Default)]
struct Collector {
    tables: Vec<TablePayload>,
    blocks: Vec<CodeBlockPayload>,
    rules: usize,
}

impl TableCompletion for Collector {
    fn deliver(&mut self, table: TablePayload, _out: &mut String) -> Result<(), SinkFailureError> {
        self.tables.push(table);
        Ok(())
    }
}

impl CodeBlockCompletion for Collector {
    fn deliver(&mut self, block: CodeBlockPayload, _out: &mut String) -> Result<(), SinkFailureError> {
        self.blocks.push(block);
        Ok(())
    }
}

impl ThematicRuleCompletion for Collector {
    fn deliver(&mut self, _out: &mut String) -> Result<(), SinkFailureError> {
        self.rules += 1;
        Ok(())
    }
}

struct Full;

impl TableCompletion for Full {
    fn deliver(&mut self, _table: TablePayload, out: &mut String) -> Result<(), SinkFailureError> {
        out.push_str("kept in place");
        Err(SinkFailureError("no room".into()))
    }
}

#[derive(Default)]
struct Numbering {
    seen: Vec<String>,
}

impl FootnoteSink for Numbering {
    fn register(&mut self, label: &str) -> Result<FootnoteNumber, SinkFailureError> {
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
