use super::*;
use trogonai_harness_terminal::engine::Grid;

fn screen_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let mut grid = Grid::new(cols, rows).expect("grid");
    grid.feed(bytes).expect("valid terminal output");
    (1..=rows)
        .map(|row| {
            let mut text = String::new();
            grid.row_text_trimmed(row, &mut text);
            text
        })
        .collect()
}

#[test]
fn a_soft_wrapped_row_and_the_navigation_hint_land_on_their_own_rows() {
    let layout = Layout::from_size(8, 10, 1).expect("layout");
    let bytes = compose_screen(b"0123456789abc\nnext\n", layout);
    let rows = screen_rows(&bytes, 10, 8);
    assert_eq!(rows[0], "0123456789");
    assert_eq!(rows[1], "abc");
    assert_eq!(rows[2], "next");
    assert!(rows[3..7].iter().all(String::is_empty));
    assert_eq!(rows[7], "full detai");
}

#[test]
fn the_body_leaves_the_last_row_for_the_navigation_hint() {
    let layout = Layout::from_size(24, 80, 1).expect("layout");
    assert_eq!(body_rows(layout), 23);
}
