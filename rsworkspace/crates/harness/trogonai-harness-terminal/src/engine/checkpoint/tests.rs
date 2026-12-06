use crate::engine::fixture::{expect_row, grid_of};
use crate::engine::reply::FeedMode;
use crate::engine::{CHECKPOINT_LEGACY_REVISION, CHECKPOINT_SCHEMA_REVISION, Cell, Grid};

use super::{
    CheckpointDecoder, CheckpointEncoder, InvalidEngineCheckpointError, MAX_HYPERLINK_POOL_BYTES, decode_hyperlink_pool,
};

const LINK: &str = "https://example.com";

fn two_links_on_one_uri() -> Vec<u8> {
    let mut encoder = CheckpointEncoder::default();
    encoder.int_u32(2).expect("a small pool");
    for params in [b"id=a".as_slice(), b"id=b".as_slice()] {
        encoder.sized_bytes(LINK.as_bytes()).expect("a short uri");
        encoder.sized_bytes(params).expect("short params");
    }
    encoder.finish()
}

#[test]
fn a_link_pool_with_truncated_params_is_not_a_checkpoint() {
    let bytes = two_links_on_one_uri();
    let mut decoder = CheckpointDecoder::new(&bytes[..bytes.len() - 1]);

    assert_eq!(
        decode_hyperlink_pool(&mut decoder, CHECKPOINT_SCHEMA_REVISION, MAX_HYPERLINK_POOL_BYTES),
        Err(InvalidEngineCheckpointError::Malformed)
    );
}

#[test]
fn a_link_pool_counts_params_against_its_byte_budget() {
    let bytes = two_links_on_one_uri();
    let mut decoder = CheckpointDecoder::new(&bytes);

    assert_eq!(
        decode_hyperlink_pool(&mut decoder, CHECKPOINT_SCHEMA_REVISION, LINK.len() + "id=a".len()),
        Err(InvalidEngineCheckpointError::Malformed)
    );
}

#[test]
fn a_revision_one_checkpoint_restores_its_links_without_params() {
    let grid = grid_of(4, 2, "\x1b]8;;https://example.com\x1b\\X\x1b]8;;\x1b\\");
    let current = grid.checkpoint_payload().expect("a grid that holds together");
    let uri_end = current
        .windows(LINK.len())
        .position(|window| window == LINK.as_bytes())
        .expect("the payload carries the link")
        + LINK.len();
    assert_eq!(&current[uri_end..uri_end + 4], &[0, 0, 0, 0]);
    assert_eq!(current.last(), Some(&0));
    let mut legacy = current[..uri_end].to_vec();
    legacy.extend_from_slice(&current[uri_end + 4..current.len() - 1]);
    legacy[4..6].copy_from_slice(&CHECKPOINT_LEGACY_REVISION.to_le_bytes());

    let restored = Grid::restore_checkpoint(&legacy).expect("a legacy checkpoint restores");

    let link = restored.cell_at(1, 1).expect("a cell").style.hyperlink_id;
    assert_eq!(restored.hyperlink_url(link), Some(LINK.as_bytes()));
    assert_eq!(restored.hyperlink_params(link), Some(b"".as_slice()));
}

#[test]
fn a_checkpoint_round_trip_preserves_a_half_read_parser() {
    let mut live = grid_of(
        12,
        4,
        "normal\x1b[?1049h\x1b[31mALT\x1b[2;4r\x1b[?6h\x1b]8;;https://example.com\x1b\\X\x1b[12;",
    );

    let payload = live.checkpoint_payload().expect("a grid that holds together");
    let mut restored = Grid::restore_checkpoint(&payload).expect("a payload of this build");
    assert_eq!(restored.checkpoint_payload().expect("a restored grid"), payload);

    live.feed(b"3H\xe7\x95").expect("bytes within the bounds");
    restored.feed(b"3H\xe7\x95").expect("bytes within the bounds");
    let fragmented = restored.checkpoint_payload().expect("a grid that holds together");
    let mut from_fragment = Grid::restore_checkpoint(&fragmented).expect("a payload of this build");

    for grid in [&mut live, &mut restored, &mut from_fragment] {
        grid.feed(b"\x8c\x1b[?1049l").expect("bytes within the bounds");
    }
    let expected = live.checkpoint_payload().expect("a grid that holds together");
    assert_eq!(restored.checkpoint_payload().expect("a restored grid"), expected);
    assert_eq!(
        from_fragment
            .checkpoint_payload()
            .expect("a grid restored mid-character"),
        expected
    );
}

#[test]
fn a_checkpoint_rejects_another_revision_a_truncation_and_trailing_bytes() {
    let grid = grid_of(4, 2, "ok");
    let payload = grid.checkpoint_payload().expect("a grid that holds together");

    let mut unsupported = payload.clone();
    let next_revision = CHECKPOINT_SCHEMA_REVISION + 1;
    unsupported[4..6].copy_from_slice(&next_revision.to_le_bytes());
    assert_eq!(
        Grid::restore_checkpoint(&unsupported),
        Err(InvalidEngineCheckpointError::UnsupportedRevision(next_revision))
    );

    assert_eq!(
        Grid::restore_checkpoint(&payload[..payload.len() - 1]),
        Err(InvalidEngineCheckpointError::Malformed)
    );

    let mut trailing = payload.clone();
    trailing.push(b'x');
    assert_eq!(
        Grid::restore_checkpoint(&trailing),
        Err(InvalidEngineCheckpointError::Malformed)
    );

    let mut wrong_magic = payload;
    wrong_magic[0] ^= 0xff;
    assert_eq!(
        Grid::restore_checkpoint(&wrong_magic),
        Err(InvalidEngineCheckpointError::Malformed)
    );
}

#[test]
fn a_checkpoint_preserves_a_buffered_synchronized_update() {
    let mut live = grid_of(10, 2, "\x1b[?2026hbuffered");
    let payload = live.checkpoint_payload().expect("a grid that holds together");
    let mut restored = Grid::restore_checkpoint(&payload).expect("a payload of this build");

    live.feed(b"\x1b[?2026l").expect("bytes within the bounds");
    restored.feed(b"\x1b[?2026l").expect("bytes within the bounds");
    expect_row(&restored, 1, "buffered");
}

#[test]
fn a_checkpoint_preserves_a_half_read_control_string() {
    let strings = grid_of(10, 2, "\x1b]8;;https://partial");
    let osc_payload = strings.checkpoint_payload().expect("a grid that holds together");
    let mut osc_restored = Grid::restore_checkpoint(&osc_payload).expect("a payload of this build");
    osc_restored
        .feed(b".example\x1b\\X\x1bP$q")
        .expect("bytes within the bounds");

    let dcs_payload = osc_restored.checkpoint_payload().expect("a grid that holds together");
    let mut dcs_restored = Grid::restore_checkpoint(&dcs_payload).expect("a payload of this build");
    let result = dcs_restored
        .feed_mode(b"m\x1b\\", FeedMode::NativeLive)
        .expect("bytes within the bounds");
    assert_eq!(result.replies.len(), 1);
    assert_eq!(result.replies[0].bytes, "\x1bP1$r0m\x1b\\");
}

#[test]
fn a_style_byte_claiming_a_bit_the_wire_form_does_not_have_is_rejected() {
    let grid = grid_of(4, 1, "\x1b[1mx");
    let payload = grid.checkpoint_payload().expect("a grid that holds together");
    let bold = crate::engine::style::StyleFlags {
        bold: true,
        ..crate::engine::style::StyleFlags::default()
    }
    .to_byte();
    /// Magic, revision, rows, cols, cell count, then the first cell's
    /// codepoint, width, combining suffix and both colour tags.
    const FIRST_CELL_STYLE_FLAGS: usize = 4 + 2 + 2 + 2 + 4 + 4 + 1 + 4 + 1 + 1;
    assert_eq!(payload[FIRST_CELL_STYLE_FLAGS], bold);

    let mut corrupt = payload;
    corrupt[FIRST_CELL_STYLE_FLAGS] |= 0xc0;
    assert_eq!(
        Grid::restore_checkpoint(&corrupt),
        Err(InvalidEngineCheckpointError::Malformed)
    );
}

#[test]
fn any_corruption_of_a_payload_is_refused_rather_than_restored() {
    let base = grid_of(24, 8, "\x1b[31mcheckpoint\u{754c}\x1b[?1049hALT");
    let payload = base.checkpoint_payload().expect("a grid that holds together");

    let mut seed = 0x4658_4350_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..256 {
        let length = (next() as usize) % (payload.len() + 17);
        let mut candidate = vec![0_u8; length];
        let copied = candidate.len().min(payload.len());
        candidate[..copied].copy_from_slice(&payload[..copied]);
        if !candidate.is_empty() {
            for _ in 0..=(next() as usize % 4) {
                let at = (next() as usize) % candidate.len();
                candidate[at] ^= (next() as u8) | 1;
            }
        }
        // Whatever the corruption, the only outcomes are a refusal or a
        // grid that holds together well enough to write itself back out.
        if let Ok(restored) = Grid::restore_checkpoint(&candidate) {
            restored.checkpoint_payload().expect("a restored grid holds together");
        }
    }
}

#[test]
fn a_checkpoint_before_a_last_column_character_is_widened_restores_what_it_covered() {
    // The sun replaces the right half of the wide character in column 4.
    let mut live = grid_of(4, 2, "ab\u{754c}\r\x1b[3C\u{2600}");
    let payload = live.checkpoint_payload().expect("a grid that holds together");
    let mut restored = Grid::restore_checkpoint(&payload).expect("a payload of this build");

    live.feed("\u{fe0f}z".as_bytes()).expect("bytes within the bounds");
    restored.feed("\u{fe0f}z".as_bytes()).expect("bytes within the bounds");
    expect_row(&live, 1, "ab\u{754c}");
    expect_row(&live, 2, "\u{2600}\u{fe0f}z");
    assert_eq!(
        live.checkpoint_payload().expect("a live grid"),
        restored.checkpoint_payload().expect("a restored grid")
    );
}

#[test]
fn a_revision_two_checkpoint_restores_without_saved_last_column_cells() {
    let grid = grid_of(4, 1, "abc");
    let current = grid.checkpoint_payload().expect("a grid that holds together");

    // Revision two ends before the flag for saved last-column cells.
    assert_eq!(current.last(), Some(&0));
    let mut legacy = current[..current.len() - 1].to_vec();
    legacy[4..6].copy_from_slice(&2_u16.to_le_bytes());
    let restored = Grid::restore_checkpoint(&legacy).expect("a revision two checkpoint");
    assert_eq!(restored.checkpoint_payload().expect("a restored grid"), current);
}

#[test]
fn checkpoints_reject_saved_last_column_cells_that_would_break_the_row() {
    let mut grid = grid_of(4, 1, "abcd");
    let mut write = grid
        .current_last_column_write()
        .expect("a character in the last column");
    // A continuation cell needs a two-cell character before it.
    write.replaced[1] = Cell {
        codepoint: '\0',
        width: 0,
        ..Cell::default()
    };
    grid.last_column_write = Some(write);
    assert_eq!(grid.checkpoint_payload(), Err(InvalidEngineCheckpointError::Malformed));
}
