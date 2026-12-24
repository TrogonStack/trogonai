use super::*;

pub(super) const MS_PER_SECOND: i64 = 1_000;

pub(super) const MS_PER_HOUR: i64 = 60 * MS_PER_MINUTE;

pub(super) const MS_PER_DAY: i64 = 24 * MS_PER_HOUR;

pub(super) const TEST_NOW: UnixMillis = UnixMillis::new(20737 * MS_PER_DAY + 8 * MS_PER_HOUR + 16 * MS_PER_MINUTE);

pub(super) const TEST_WIDTHS: [u16; 9] = [40, 48, 56, 64, 80, 100, 120, 180, 240];
