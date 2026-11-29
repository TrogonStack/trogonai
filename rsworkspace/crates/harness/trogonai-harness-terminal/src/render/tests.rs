use super::*;

#[test]
fn a_colour_is_written_the_way_the_contract_writes_it() {
    assert_eq!(
        serde_json::to_string(&CellColor::Default).expect("a colour writes down"),
        r#"{"default":{}}"#
    );
    assert_eq!(
        serde_json::to_string(&CellColor::Indexed(9)).expect("a colour writes down"),
        r#"{"indexed":9}"#
    );
    let rgb = CellColor::Rgb {
        red: 1,
        green: 2,
        blue: 3,
    };
    let written = serde_json::to_string(&rgb).expect("a colour writes down");
    assert_eq!(written, r#"{"rgb":{"red":1,"green":2,"blue":3}}"#);
    assert_eq!(
        serde_json::from_str::<CellColor>(&written).expect("and reads back"),
        rgb
    );
}

#[test]
fn a_size_no_terminal_has_is_refused_on_the_way_in() {
    assert!(serde_json::from_str::<Dimensions>(r#"{"rows":0,"columns":80}"#).is_err());
    let size = serde_json::from_str::<Dimensions>(r#"{"rows":24,"columns":80}"#).expect("a size a terminal has");
    assert_eq!(
        serde_json::to_string(&size).expect("a size writes down"),
        r#"{"rows":24,"columns":80}"#
    );
}

fn blanks(count: usize) -> Vec<RenderCell> {
    vec![RenderCell::default(); count]
}

fn character(text: &str) -> RenderCell {
    RenderCell {
        kind: CellKind::Single,
        text: text.to_owned(),
        style: CellStyle::default(),
    }
}

fn snapshot(cells: Vec<RenderCell>) -> Result<RenderSnapshot, InvalidRenderSnapshotError> {
    RenderSnapshot::new(
        Dimensions::new(2, 4).expect("a small screen"),
        RenderCursor::at(0, 0),
        TerminalModes::default(),
        cells,
    )
}

#[test]
fn a_terminal_has_at_least_one_row_and_column_and_not_too_many() {
    assert!(Dimensions::new(24, 80).is_ok());
    assert_eq!(Dimensions::new(0, 80), Err(InvalidDimensionsError));
    assert_eq!(Dimensions::new(24, 0), Err(InvalidDimensionsError));
    assert_eq!(Dimensions::new(MAX_DIMENSION + 1, 80), Err(InvalidDimensionsError));
    assert_eq!(Dimensions::new(24, 80).expect("a screen").cell_count(), 24 * 80);
}

#[test]
fn a_screen_is_exactly_as_many_cells_as_it_has() {
    assert!(snapshot(blanks(8)).is_ok());
    assert_eq!(snapshot(blanks(7)), Err(InvalidRenderSnapshotError::Shape));
    assert_eq!(snapshot(blanks(9)), Err(InvalidRenderSnapshotError::Shape));
}

#[test]
fn the_cursor_is_on_the_screen_it_belongs_to() {
    let off_the_bottom = RenderSnapshot::new(
        Dimensions::new(2, 4).expect("a small screen"),
        RenderCursor::at(2, 0),
        TerminalModes::default(),
        blanks(8),
    );
    assert_eq!(off_the_bottom, Err(InvalidRenderSnapshotError::Shape));
}

#[test]
fn a_cell_holds_what_its_kind_holds() {
    let mut cells = blanks(8);
    cells[0] = RenderCell {
        kind: CellKind::Blank,
        text: "x".to_owned(),
        style: CellStyle::default(),
    };
    assert_eq!(snapshot(cells), Err(InvalidRenderSnapshotError::Cell));

    let mut cells = blanks(8);
    cells[0] = RenderCell {
        kind: CellKind::Single,
        text: String::new(),
        style: CellStyle::default(),
    };
    assert_eq!(snapshot(cells), Err(InvalidRenderSnapshotError::Cell));
}

#[test]
fn a_wide_character_takes_the_column_after_it_and_nothing_else_may() {
    let mut cells = blanks(8);
    cells[0] = RenderCell {
        kind: CellKind::Wide,
        text: "\u{4e16}".to_owned(),
        style: CellStyle::default(),
    };
    cells[1] = RenderCell {
        kind: CellKind::Continuation,
        text: String::new(),
        style: CellStyle::default(),
    };
    assert!(snapshot(cells).is_ok());

    let mut unfollowed = blanks(8);
    unfollowed[0] = RenderCell {
        kind: CellKind::Wide,
        text: "\u{4e16}".to_owned(),
        style: CellStyle::default(),
    };
    assert_eq!(snapshot(unfollowed), Err(InvalidRenderSnapshotError::Cell));

    let mut orphaned = blanks(8);
    orphaned[1] = RenderCell {
        kind: CellKind::Continuation,
        text: String::new(),
        style: CellStyle::default(),
    };
    assert_eq!(snapshot(orphaned), Err(InvalidRenderSnapshotError::Cell));
}

#[test]
fn a_wide_character_in_the_last_column_has_nowhere_to_go() {
    let mut cells = blanks(8);
    cells[3] = RenderCell {
        kind: CellKind::Wide,
        text: "\u{4e16}".to_owned(),
        style: CellStyle::default(),
    };
    assert_eq!(snapshot(cells), Err(InvalidRenderSnapshotError::Cell));
}

#[test]
fn a_cell_carries_no_more_text_than_a_cell_carries() {
    let mut cells = blanks(8);
    cells[0] = character(&"x".repeat(MAX_CELL_TEXT_BYTES + 1));
    assert_eq!(snapshot(cells), Err(InvalidRenderSnapshotError::TooLarge));
}

#[test]
fn a_screen_reads_back_what_it_was_given() {
    let mut cells = blanks(8);
    cells[5] = character("h");
    let screen = snapshot(cells).expect("a small screen");
    assert_eq!(screen.dimensions().rows(), 2);
    assert_eq!(screen.cursor(), RenderCursor::at(0, 0));
    assert!(screen.modes().autowrap);
    assert_eq!(screen.cells()[5].text, "h");
}
