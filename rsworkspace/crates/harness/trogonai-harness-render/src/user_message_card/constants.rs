pub(super) const RESET_STYLE: &[u8] = b"\x1b[0m";

pub(super) const PROMPT_TEXT_STYLE: &[u8] = b"\x1b[1m";

pub(super) const RESTORE_PROMPT_TEXT_STYLE: &[u8] = b"\x1b[0m\x1b[1m";

pub(super) const USER_TURN_RAIL: &[u8] = "┃".as_bytes();

pub(super) const OSC8_PREFIX: &[u8] = b"\x1b]8;;";

pub(super) const OSC8_TERMINATOR: &[u8] = b"\x1b\\";

pub(super) const OSC8_CLOSE: &[u8] = b"\x1b]8;;\x1b\\";

pub(super) const MAX_IMAGE_PLACEHOLDER_LEN: usize = b"[Image #".len() + usize::MAX.ilog10() as usize + 2;
