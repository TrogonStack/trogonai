use super::*;
use trogonai_harness_types::local_time::{MAX_TIMESTAMP_MS, Zone, pin_zone};

const AT: i64 = 1_704_164_645_006;

#[test]
fn full_transcript_metadata_formats_an_entry_header_in_local_time() {
    let mut buf = [0u8; 64];
    let utc = pin_zone(Zone::utc());
    assert_eq!(
        format_header(&mut buf, AT, Kind::Prompt),
        Some("2024-01-02 03:04:05.006 UTC · Prompt")
    );
    drop(utc);
    let _new_york = pin_zone(Zone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap());
    assert_eq!(
        format_header(&mut buf, AT, Kind::Prompt),
        Some("2024-01-01 22:04:05.006 EST · Prompt")
    );
}

#[test]
fn full_transcript_metadata_rejects_unsupported_timestamps() {
    let mut buf = [0u8; 64];
    let _utc = pin_zone(Zone::utc());
    assert!(format_header(&mut buf, 0, Kind::Response).is_none());
    assert!(format_header(&mut buf, -1, Kind::Tool).is_none());
    assert!(format_header(&mut buf, MAX_TIMESTAMP_MS + 1, Kind::Tool).is_none());
    assert!(format_header(&mut buf, MAX_TIMESTAMP_MS, Kind::Tool).is_some());
}
