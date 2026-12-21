use super::*;
use crate::check::{Code, DocumentSummary, Finding};
use crate::scan::Position;

#[test]
fn a_finding_leads_with_an_editor_position() {
    let report = Report {
        documents: vec![],
        findings: vec![Finding {
            path: "AGENTS.md".into(),
            at: Position { line: 3, column: 5 },
            code: Code::BrokenLink,
            message: "link target `x.md` does not exist".into(),
            hint: None,
        }],
    };
    assert!(text(&report).starts_with("AGENTS.md:3:5: error[broken-link]: link target `x.md` does not exist\n"));
}

#[test]
fn the_json_form_is_byte_stable() {
    let report = Report {
        documents: vec![DocumentSummary {
            path: "AGENTS.md".into(),
            kind: DocumentKind::Instructions,
            bytes: 12,
            estimated_tokens: 3,
        }],
        findings: vec![Finding {
            path: "AGENTS.md".into(),
            at: Position { line: 3, column: 5 },
            code: Code::BrokenLink,
            message: "link target `x.md` does not exist".into(),
            hint: Some("fix it".into()),
        }],
    };
    assert_eq!(
        json(&report).to_string(),
        "{\"documents\":[{\"path\":\"AGENTS.md\",\"kind\":\"instructions\",\"bytes\":12,\"estimated_tokens\":3}],\"findings\":[{\"path\":\"AGENTS.md\",\"line\":3,\"column\":5,\"severity\":\"error\",\"code\":\"broken-link\",\"message\":\"link target `x.md` does not exist\",\"hint\":\"fix it\"}],\"errors\":1,\"warnings\":0}"
    );
}
