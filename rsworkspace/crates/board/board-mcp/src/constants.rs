include!(concat!(env!("OUT_DIR"), "/constants.rs"));

pub(crate) const BOARD_ID_FORMAT: &str =
    "`brd_` followed by 26 lowercase ULID characters, such as `brd_01hzx3k5m7n9p1q3r5s7t9v0w2`";
