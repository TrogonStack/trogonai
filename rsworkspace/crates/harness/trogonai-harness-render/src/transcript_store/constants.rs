pub(super) const DARK_TO_LIGHT: [(&[u8], &[u8]); 6] = [
    (b"\x1b[1;38;5;255m", b"\x1b[1;38;5;235m"),
    (b"\x1b[38;5;255m", b"\x1b[38;5;235m"),
    (b"\x1b[1;38;5;252m", b"\x1b[1;38;5;238m"),
    (b"\x1b[38;5;252m", b"\x1b[38;5;238m"),
    (b"\x1b[38;5;250m", b"\x1b[38;5;241m"),
    (b"\x1b[38;5;245m", b"\x1b[38;5;247m"),
];

pub(super) const LIGHT_TO_DARK: [(&[u8], &[u8]); 6] = [
    (b"\x1b[1;38;5;235m", b"\x1b[1;38;5;255m"),
    (b"\x1b[38;5;235m", b"\x1b[38;5;255m"),
    (b"\x1b[1;38;5;238m", b"\x1b[1;38;5;252m"),
    (b"\x1b[38;5;238m", b"\x1b[38;5;252m"),
    (b"\x1b[38;5;241m", b"\x1b[38;5;250m"),
    (b"\x1b[38;5;247m", b"\x1b[38;5;245m"),
];

/// An evicting retention pass frees this fraction of the cap below it.
pub(super) const RETENTION_LOW_WATER_DIVISOR: usize = 8;

/// The smallest slack worth freeing; smaller caps evict exactly to the cap.
pub(super) const RETENTION_MIN_SLACK_BYTES: usize = 1024;
