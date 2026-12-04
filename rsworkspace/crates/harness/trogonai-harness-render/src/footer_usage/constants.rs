use super::*;

/// Most model rows on screen at once; the window scrolls over the rest.
pub const MAX_MODEL_ROWS: usize = 10;

pub(super) const MAX_LINES: usize = 40;

pub(super) const MS_PER_MINUTE: i64 = 60_000;

pub(super) const MINUTES_PER_DAY: i64 = 24 * 60;

pub(super) const NAME_BYTES: usize = 256;

pub(super) const LABEL_BYTES: usize = 128;

pub(super) const HEADING_BYTES: usize = 320;

pub(super) const SHORT_TEXT_BYTES: usize = 64;

pub(super) const URL_BYTES: usize = 512;

pub(super) const SPEED_BYTES: usize = 8;

pub(super) const EFFORT_BYTES: usize = 8;

pub(super) const EFFORT_SOURCE_BYTES: usize = 7;

pub(super) const PROSE_BYTES: usize = 4096;

pub(super) const DETAIL_ROWS: usize = 2 + 4 + 1 + 4 + 1 + 4;

pub(super) const PERIOD_HEADER: [Cell<'static>; 4] = [
    Cell::left("period", 8),
    Cell::right("spent", 11),
    Cell::right("requests", 10),
    Cell::right("tokens", 8),
];

pub(super) const GUTTER: usize = 2;

pub(super) const DETAIL_PERIOD_HEADER: [Cell<'static>; 5] = [
    Cell::left("period", 8),
    Cell::right("spent", 11),
    Cell::right("share", 8),
    Cell::right("requests", 10),
    Cell::right("tokens", 8),
];

pub(super) const TOKENS_HEADER_WIDE: [Cell<'static>; 6] = [
    Cell::left("tokens", 8),
    Cell::right("input", 9),
    Cell::right("output", 9),
    Cell::right("reasoning", 11),
    Cell::right("cache read", 12),
    Cell::right("cache write", 13),
];

pub(super) const TOKENS_HEADER_NARROW: [Cell<'static>; 6] = [
    Cell::left("tokens", 6),
    Cell::right("in", 7),
    Cell::right("out", 7),
    Cell::right("reason", 8),
    Cell::right("cache rd", 10),
    Cell::right("cache wr", 10),
];

pub(super) const PERF_HEADER_WIDE: [Cell<'static>; 5] = [
    Cell::left("perf", 8),
    Cell::right("cache hit", 11),
    Cell::right("p90 ttft", 10),
    Cell::right("p90 tok/s", 11),
    Cell::right("errors", 8),
];

/// 38 columns, so every perf column shows down to 40-column terminals.
pub(super) const PERF_HEADER_NARROW: [Cell<'static>; 5] = [
    Cell::left("perf", 5),
    Cell::right("cache hit", 10),
    Cell::right("p90 ttft", 9),
    Cell::right("tok/s", 7),
    Cell::right("errors", 7),
];

/// The Codex limit table's columns, so both plans read alike.
pub(super) const GROK_LIMIT_HEADER: [Cell<'static>; 5] = [
    Cell::left("limit", 7),
    Cell::right("window", 6),
    Cell::right("used", 7),
    Cell::right("", 2),
    Cell::left("resets", 10),
];

pub(super) const CODEX_TOKENS_HEADER: [Cell<'static>; 2] = [Cell::left("period", 10), Cell::right("tokens", 10)];

/// A gap, the speed (`standard`, `fast`) and the share.
pub(super) const MODEL_TAIL_WIDTH: usize = 2 + 8 + 7;

/// Wide enough for `where (month)`, so Tab never shifts the columns.
pub(super) const WHERE_LABEL_WIDTH: usize = 16;

pub(super) const RECORD_COLUMNS: [Column; 6] = [
    Column::left("record", 12, 0),
    Column::right("peak day", 11, 1),
    Column::right("longest chat", 15, 3),
    Column::right("streak", 9, 2),
    Column::right("best streak", 14, 5),
    Column::right("chats", 10, 4),
];

pub(super) const HABITS_COLUMNS: [Column; 3] = [
    Column::left("habits", 12, 0),
    Column::right("fast mode", 12, 2),
    Column::right("reasoning", 12, 1),
];

pub(super) const MAX_COLUMNS: u8 = 8;

pub(super) const SCALES: [(u64, &str); 4] = [
    (1_000_000_000_000, "T"),
    (1_000_000_000, "B"),
    (1_000_000, "M"),
    (1_000, "K"),
];
