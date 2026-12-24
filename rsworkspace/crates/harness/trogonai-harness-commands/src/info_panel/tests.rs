use super::*;

#[test]
fn an_empty_list_reads_as_none() {
    let row = InfoPanelRow::bullets("Session grants", Vec::new());
    assert_eq!(row.lines(), ["none"]);
    assert!(!row.is_bulleted());
}

#[test]
fn a_list_keeps_its_items_as_bullets() {
    let row = InfoPanelRow::bullets("Session grants", vec!["a".to_owned(), "b".to_owned()]);
    assert_eq!(row.lines(), ["a", "b"]);
    assert!(row.is_bulleted());
}
