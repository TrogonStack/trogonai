use crate::engine::Grid;

use super::HYPERLINK_COMPACT_INTERVAL;

const FIRST: &str = "\x1b]8;id=trogonai-1;https://example.com\x1b\\";
const SECOND: &str = "\x1b]8;id=trogonai-2;https://example.com\x1b\\";
const CLOSE: &str = "\x1b]8;;\x1b\\";

fn link_at(grid: &Grid, row: u16, col: u16) -> u32 {
    grid.cell_at(row, col).expect("a cell").style.hyperlink_id
}

#[test]
fn link_identity_survives_row_diffs_and_checkpoints() {
    let previous = Grid::new(20, 3).expect("a grid");
    let mut next = previous.frame_copy();
    next.feed(format!("\x1b[1;1H{FIRST}abc{CLOSE}\x1b[2;1H{FIRST}def{CLOSE}\x1b[3;1H{SECOND}ghi{CLOSE}").as_bytes())
        .expect("bytes within the bounds");
    assert_eq!(link_at(&next, 1, 1), link_at(&next, 2, 1));
    assert_ne!(link_at(&next, 1, 1), link_at(&next, 3, 1));

    let payload = next.checkpoint_payload().expect("a checkpoint");
    let restored = Grid::restore_checkpoint(&payload).expect("a restored grid");
    assert_eq!(
        restored.hyperlink_params(link_at(&restored, 2, 1)),
        Some(b"id=trogonai-1".as_slice())
    );
    assert_eq!(
        restored.hyperlink_params(link_at(&restored, 3, 1)),
        Some(b"id=trogonai-2".as_slice())
    );

    let mut diff = String::new();
    previous.diff_to(&restored, &mut diff);
    assert_eq!(diff.matches(FIRST).count(), 2, "{diff:?}");
    assert_eq!(diff.matches(SECOND).count(), 1, "{diff:?}");
    assert!(!diff.contains("\x1b]8;;https://example.com"), "{diff:?}");
}

#[test]
fn a_reopened_link_with_new_params_is_a_new_link() {
    let mut grid = Grid::new(8, 1).expect("a grid");
    grid.feed(b"\x1b]8;id=trogonai-old;https://example.com\x1b\\X\x1b]8;id=trogonai-new;https://example.com\x1b\\Y")
        .expect("bytes within the bounds");

    assert_eq!(grid.hyperlink_count(), 2);
    assert_eq!(grid.hyperlink_params(1), Some(b"id=trogonai-old".as_slice()));
    assert_eq!(grid.hyperlink_params(2), Some(b"id=trogonai-new".as_slice()));
}

#[test]
fn scrolled_repeated_link_ids_do_not_exhaust_the_pool() {
    let mut grid = Grid::new(16, 4).expect("a grid");
    let uri = format!("https://example.com/{}", "x".repeat(2030));
    for index in 0..2300 {
        grid.feed(format!("\x1b]8;id=trogonai-{index};{uri}\x1b\\x{CLOSE}\r\n").as_bytes())
            .expect("old links are reclaimed before the pool fills");
    }

    assert!(grid.hyperlink_count() <= HYPERLINK_COMPACT_INTERVAL);
    assert!(grid.hyperlink_pool_bytes < super::super::MAX_HYPERLINK_POOL_BYTES);
}

#[test]
fn compaction_runs_on_a_cadence_rather_than_every_near_full_frame() {
    let mut grid = Grid::new(260, 1).expect("a grid");
    for index in 0..255 {
        grid.feed(format!("\x1b]8;id=trogonai-{index};https://example.com/x\x1b\\x{CLOSE}").as_bytes())
            .expect("bytes within the bounds");
    }
    grid.feed(format!("\x1b]8;id=trogonai-dead;https://example.com/x\x1b\\{CLOSE}").as_bytes())
        .expect("bytes within the bounds");
    assert_eq!(grid.hyperlink_count(), 256);

    grid.feed(format!("\x1b[1;1H\x1b]8;id=trogonai-next;https://example.com/x\x1b\\x{CLOSE}").as_bytes())
        .expect("bytes within the bounds");
    assert_eq!(grid.hyperlink_count(), 256);
    let next_scan = grid.next_hyperlink_compaction_at;
    assert!(next_scan > grid.hyperlink_count());

    grid.feed(format!("\x1b[1;2H\x1b]8;id=trogonai-next-2;https://example.com/x\x1b\\x{CLOSE}").as_bytes())
        .expect("bytes within the bounds");
    assert_eq!(grid.hyperlink_count(), 257);
    assert_eq!(grid.next_hyperlink_compaction_at, next_scan);
}

#[test]
fn compaction_keeps_the_saved_screen_and_cursor_links() {
    let mut grid = Grid::new(16, 3).expect("a grid");
    grid.feed(format!("\x1b]8;id=trogonai-keep;https://example.com/keep\x1b\\K\x1b7{CLOSE}").as_bytes())
        .expect("bytes within the bounds");
    grid.feed(b"\x1b[?1049h").expect("bytes within the bounds");
    for index in 0..300 {
        grid.feed(format!("\x1b]8;id=trogonai-temp-{index};https://example.com/tmp\x1b\\x{CLOSE}\r\n").as_bytes())
            .expect("bytes within the bounds");
    }
    assert!(grid.hyperlink_count() <= HYPERLINK_COMPACT_INTERVAL);
    grid.feed(b"\x1b[?1049l").expect("bytes within the bounds");

    let retained = link_at(&grid, 1, 1);
    assert_eq!(grid.cell_at(1, 1).expect("a cell").codepoint, 'K');
    assert_eq!(grid.hyperlink_params(retained), Some(b"id=trogonai-keep".as_slice()));
    assert_eq!(grid.saved_cursor.expect("a saved cursor").style.hyperlink_id, retained);

    let payload = grid.checkpoint_payload().expect("a checkpoint");
    let recovered = Grid::restore_checkpoint(&payload).expect("a restored grid");
    assert_eq!(
        recovered.hyperlink_params(link_at(&recovered, 1, 1)),
        Some(b"id=trogonai-keep".as_slice())
    );
}
