use trogonai_harness_terminal::engine::{FeedMode, Grid};

pub struct TerminalHistory {
    grid: Grid,
    history: Vec<String>,
    wire: Vec<u8>,
    pub frames: Vec<Vec<String>>,
}

impl TerminalHistory {
    pub fn new(rows: u16, cols: u16) -> Self {
        let mut grid = Grid::new(cols, rows).expect("fixture dimensions are valid");
        grid.set_defer_sync_updates(false);
        Self {
            grid,
            history: Vec::new(),
            wire: Vec::new(),
            frames: Vec::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for byte in bytes {
            let before = self.screen_rows();
            let result = self
                .grid
                .feed_mode(&[*byte], FeedMode::JournalReplay)
                .expect("native output is valid VT input");
            self.wire.push(*byte);
            if self.wire.ends_with(b"\x1b[?2026l") {
                self.frames.push(self.screen_rows());
            }
            if self.wire.ends_with(b"\x1b[3J") {
                self.history.clear();
            }
            if result.stats.scroll_rows > 0 && self.scroll_reaches_history(*byte) {
                self.history
                    .extend(before.into_iter().take(usize::from(result.stats.scroll_rows)));
            }
        }
    }

    fn scroll_reaches_history(&self, byte: u8) -> bool {
        if self
            .grid
            .render_snapshot()
            .expect("valid grid")
            .modes()
            .alternate_screen
        {
            return false;
        }
        if byte == b'M'
            && let Some(start) = self.wire.windows(2).rposition(|bytes| bytes == b"\x1b[")
            && self.wire[start + 2..self.wire.len() - 1]
                .iter()
                .all(|byte| (0x20..=0x3f).contains(byte))
        {
            return false;
        }
        let replies = self
            .grid
            .clone()
            .feed_mode(b"\x1bP$qr\x1b\\", FeedMode::NativeLive)
            .expect("the fixture can query the public VT scroll region")
            .replies;
        replies.iter().any(|reply| reply.bytes.starts_with("\x1bP1$r1;"))
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        assert_eq!(rows, self.grid.rows(), "these fixtures resize width only");
        self.grid.resize(cols, rows).expect("valid resized dimensions");
    }

    pub fn screen_rows(&self) -> Vec<String> {
        (1..=self.grid.rows())
            .map(|row| {
                let mut text = String::new();
                self.grid.row_text_trimmed(row, &mut text);
                text
            })
            .collect()
    }

    pub fn screen(&self) -> String {
        self.screen_rows().join("\n")
    }

    pub fn rows(&self) -> Vec<String> {
        self.history.iter().cloned().chain(self.screen_rows()).collect()
    }

    pub fn retain(&self, home: &std::path::Path) {
        std::fs::write(
            home.join("prompt-wire.internal.trogonai.md"),
            format!("{:?}", String::from_utf8_lossy(&self.wire)),
        )
        .expect("the fixture retains its actual terminal output");
    }

    pub fn assert_once_in_order(&self, markers: &[&str]) -> Vec<usize> {
        let rows = self.rows();
        let mut previous = None;
        markers
            .iter()
            .map(|marker| {
                let matches: Vec<_> = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| row.contains(marker))
                    .map(|(index, _)| index)
                    .collect();
                assert_eq!(
                    matches.len(),
                    1,
                    "{marker:?} must occur once in terminal history: matches={matches:?}\n{}",
                    rows.join("\n")
                );
                let index = matches[0];
                assert!(
                    previous.is_none_or(|previous| index > previous),
                    "{marker:?} must follow the earlier marker\n{}",
                    rows.join("\n")
                );
                previous = Some(index);
                index
            })
            .collect()
    }
}

#[test]
fn vt_history_records_scrolled_rows_once_and_does_not_count_repaints() {
    let mut terminal = TerminalHistory::new(3, 40);
    terminal.feed(b"FIRST\r\nSECOND\r\nTHIRD\r\nFOURTH");
    terminal.feed(b"\x1b[1;1HSECOND\x1b[2;1HTHIRD\x1b[3;1HFOURTH");
    terminal.assert_once_in_order(&["FIRST", "SECOND", "THIRD", "FOURTH"]);
    terminal.feed(b"\x1b[2S\x1b[2;1HFIFTH");
    terminal.assert_once_in_order(&["FIRST", "SECOND", "THIRD", "FOURTH", "FIFTH"]);
    terminal.feed(b"\x1b[3J");
    assert!(!terminal.rows().join("\n").contains("FIRST"));
}

#[test]
fn vt_history_ignores_line_deletion_partial_regions_and_alternate_screen() {
    let mut terminal = TerminalHistory::new(3, 40);
    terminal.feed(b"FIRST\r\nSECOND\r\nTHIRD\x1b[1;1H\x1b[M");
    assert!(!terminal.rows().join("\n").contains("FIRST"));
    terminal.feed(b"\x1b[2;3r\x1b[3;1HPARTIAL\r\n\x1b[2J");
    assert!(!terminal.rows().join("\n").contains("PARTIAL"));
    terminal.feed(b"\x1b[r\x1b[?1049hALTERNATE\r\nX\r\nY\r\nZ\x1b[?1049l");
    assert!(!terminal.rows().join("\n").contains("ALTERNATE"));
}
