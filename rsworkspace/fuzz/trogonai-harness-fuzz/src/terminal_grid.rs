//! Terminal engine properties: reads of any size reach one state, a restored
//! checkpoint saves itself again, and a repaint diff shows the next frame.

use arbitrary::Arbitrary;
use trogonai_harness_terminal::engine::Grid;

const PIECES: &[&[u8]] = &[
    b"a",
    b"Hello",
    b" ",
    "\u{e9}".as_bytes(),
    "\u{754c}".as_bytes(),
    "\u{1f600}".as_bytes(),
    "e\u{301}".as_bytes(),
    "\u{1f44d}\u{1f3fd}".as_bytes(),
    "\u{1f1fa}\u{1f1f8}".as_bytes(),
    "\u{2600}\u{fe0f}".as_bytes(),
    b"\xff",
    b"\xe7\x95",
    b"\r",
    b"\n",
    b"\t",
    b"\x08",
    b"\x07",
    b"\x1b7",
    b"\x1b8",
    b"\x1bM",
    b"\x1bD",
    b"\x1bE",
    b"\x1bc",
    b"\x1b[?1049h",
    b"\x1b[?1049l",
    b"\x1b[?7l",
    b"\x1b[?7h",
    b"\x1b[?6h",
    b"\x1b[?6l",
    b"\x1b[4h",
    b"\x1b[4l",
    b"\x1b[?25l",
    b"\x1b]8;;https://e.x/1\x1b\\",
    b"\x1b]8;;\x1b\\",
    b"\x1b]0;title\x07",
    b"\x1bPq#0\x1b\\",
    b"\x1b[38;2;10;20;30m",
    b"\x1b[48;5;236m",
    b"\x1b",
];

const CSI_FINALS: &[u8] = b"ABCDEFGHJKSTXdfmr@LMPhlnsu";

const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;

/// One unit of generated terminal output.
#[derive(Debug, Clone, Arbitrary)]
pub enum Piece {
    Text(u8),
    Csi {
        private: bool,
        params: Vec<u16>,
        final_byte: u8,
    },
    Raw(u8),
}

#[derive(Debug, Clone, Arbitrary)]
pub struct Input {
    cols: u8,
    rows: u8,
    pieces: Vec<Piece>,
    read_sizes: Vec<u8>,
    split: u16,
}

impl Input {
    fn size(&self) -> (u16, u16) {
        (u16::from(self.cols) % 40 + 1, u16::from(self.rows) % 10 + 1)
    }

    /// The generated output.
    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for piece in self.pieces.iter().take(49) {
            match piece {
                Piece::Text(index) => out.extend_from_slice(PIECES[usize::from(*index) % PIECES.len()]),
                Piece::Csi {
                    private,
                    params,
                    final_byte,
                } => {
                    out.extend_from_slice(b"\x1b[");
                    if *private {
                        out.push(b'?');
                    }
                    for (index, param) in params.iter().take(4).enumerate() {
                        if index > 0 {
                            out.push(b';');
                        }
                        out.extend_from_slice((param % 301).to_string().as_bytes());
                    }
                    out.push(CSI_FINALS[usize::from(*final_byte) % CSI_FINALS.len()]);
                }
                Piece::Raw(byte) if !matches!(*byte, CAN | SUB) => out.push(*byte),
                Piece::Raw(_) => {}
            }
        }
        out
    }

    fn reads<'a>(&self, bytes: &'a [u8]) -> Vec<&'a [u8]> {
        let mut reads = Vec::new();
        let mut sizes = self.read_sizes.iter().cycle();
        let mut offset = 0;
        while offset < bytes.len() {
            let size = sizes.next().map_or(1, |size| usize::from(size % 16) + 1);
            let end = bytes.len().min(offset + size);
            reads.push(&bytes[offset..end]);
            offset = end;
        }
        reads
    }
}

type Link = Option<(Vec<u8>, Vec<u8>)>;

/// What a grid shows: cells with links by target and suffixes by text, since
/// separate grids keep separate pools.
fn screen(grid: &Grid, rows: u16, cols: u16) -> Vec<(char, u8, String, Link, String)> {
    let mut cells = Vec::new();
    for row in 1..=rows {
        for col in 1..=cols {
            let cell = grid.cell_at(row, col).expect("a cell inside the grid");
            let link: Link = match cell.style.hyperlink_id {
                0 => None,
                id => Some((
                    grid.hyperlink_url(id).expect("a pooled link").to_vec(),
                    grid.hyperlink_params(id).expect("pooled parameters").to_vec(),
                )),
            };
            let mut style = cell.style;
            style.hyperlink_id = 0;
            let suffix = grid
                .combining_suffix(cell.combining_suffix_id)
                .unwrap_or_default()
                .to_owned();
            cells.push((cell.codepoint, cell.width, format!("{style:?}"), link, suffix));
        }
    }
    cells
}

fn grid(cols: u16, rows: u16) -> Grid {
    Grid::new(cols, rows).expect("a grid of a usable size")
}

/// Output split into reads of any size reaches the same state.
pub fn split_reads_reach_the_same_state(input: &Input) {
    let (cols, rows) = input.size();
    let bytes = input.bytes();
    let mut whole = grid(cols, rows);
    let mut pieces = grid(cols, rows);
    let whole_fed = whole.feed(&bytes);
    let pieces_fed = input.reads(&bytes).into_iter().try_for_each(|read| pieces.feed(read));
    assert_eq!(whole_fed.is_err(), pieces_fed.is_err());
    if whole_fed.is_err() {
        return;
    }
    assert_eq!(screen(&whole, rows, cols), screen(&pieces, rows, cols));
    assert_eq!(whole.render_snapshot(), pieces.render_snapshot());
    assert_eq!(
        whole.checkpoint_payload().is_err(),
        pieces.checkpoint_payload().is_err()
    );
}

/// A restored checkpoint saves the same state again.
pub fn restored_checkpoint_saves_the_same_state(input: &Input) {
    let (cols, rows) = input.size();
    let mut source = grid(cols, rows);
    if source.feed(&input.bytes()).is_err() {
        return;
    }
    let Ok(state) = source.checkpoint_payload() else {
        return;
    };
    let restored = Grid::restore_checkpoint(&state).expect("a payload this engine wrote");
    assert_eq!(restored.checkpoint_payload().expect("a restored grid"), state);
}

/// A terminal in its default modes shows each frame after its repaint diff.
pub fn repaint_diff_shows_the_next_frame(input: &Input) {
    let (cols, rows) = input.size();
    let bytes = input.bytes();
    let split = usize::from(input.split) % (bytes.len() + 1);
    let mut previous = grid(cols, rows);
    if previous.feed(&bytes[..split]).is_err() {
        return;
    }
    let mut next = previous.clone();
    if next.feed(&bytes[split..]).is_err() {
        return;
    }
    let mut terminal = grid(cols, rows);
    for frame in [&previous, &next] {
        let mut diff = String::new();
        terminal.diff_to(frame, &mut diff);
        terminal.feed(diff.as_bytes()).expect("a repaint within the bounds");
        assert_eq!(screen(&terminal, rows, cols), screen(frame, rows, cols));
    }
}

pub fn check(input: &Input) {
    split_reads_reach_the_same_state(input);
    restored_checkpoint_saves_the_same_state(input);
    repaint_diff_shows_the_next_frame(input);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(indices: &[u8]) -> Input {
        Input {
            cols: 9,
            rows: 3,
            pieces: indices.iter().copied().map(Piece::Text).collect(),
            read_sizes: vec![1, 3, 2],
            split: 2,
        }
    }

    #[test]
    fn mixed_output_passes_every_property() {
        check(&text(&[1, 3, 4, 5, 6, 7, 8, 9, 32, 5, 33, 36, 37, 13]));
    }

    #[test]
    fn broken_utf8_between_reads_passes_every_property() {
        check(&text(&[11, 10, 5, 4]));
    }

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("terminal_grid", check);
    }
}
