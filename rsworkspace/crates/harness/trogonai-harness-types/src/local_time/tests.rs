use super::*;

const JULY_2024: i64 = 1_720_000_000_000;
const NOVEMBER_2023: i64 = 1_700_000_060_000;

fn zone(rule: &str) -> Zone {
    Zone::posix(rule).expect("a valid POSIX rule")
}

#[test]
fn utc_reads_the_timestamp_as_it_is() {
    let reading = LocalReading::in_zone(1_622_924_906_789, &Zone::utc()).unwrap();
    assert_eq!(reading.to_string(), "2021-06-05 20:28:26.789 UTC");
}

#[test]
fn a_zone_east_of_utc_moves_the_date_forward() {
    let reading = LocalReading::in_zone(NOVEMBER_2023, &zone("IST-5:30")).unwrap();
    assert_eq!(reading.to_string(), "2023-11-15 03:44:20.000 IST");
}

#[test]
fn daylight_saving_follows_each_timestamps_own_date() {
    let rule = zone("EST5EDT,M3.2.0,M11.1.0");
    assert_eq!(
        LocalReading::in_zone(JULY_2024, &rule).unwrap().to_string(),
        "2024-07-03 05:46:40.000 EDT"
    );
    assert_eq!(
        LocalReading::in_zone(NOVEMBER_2023, &rule).unwrap().to_string(),
        "2023-11-14 17:14:20.000 EST"
    );
}

#[test]
fn a_timestamp_outside_1970_through_9999_has_no_reading() {
    let utc = Zone::utc();
    assert_eq!(LocalReading::in_zone(-1, &utc), None);
    assert_eq!(LocalReading::in_zone(MAX_TIMESTAMP_MS + 1, &utc), None);
    assert!(LocalReading::in_zone(MAX_TIMESTAMP_MS, &utc).is_some());
}

#[test]
fn a_shift_out_of_range_falls_back_to_utc() {
    let west = zone("MST7");
    let reading = LocalReading::in_zone(1, &west).unwrap();
    assert_eq!(reading.to_string(), "1970-01-01 00:00:00.001 UTC");
    let east = zone("JST-9");
    let reading = LocalReading::in_zone(MAX_TIMESTAMP_MS, &east).unwrap();
    assert_eq!(reading.to_string(), "9999-12-31 23:59:59.999 UTC");
}

#[test]
fn an_abbreviation_that_is_not_a_plain_token_becomes_its_offset() {
    assert_eq!(ZoneLabel::from_abbreviation("", 20_700).as_str(), "+0545");
    assert_eq!(ZoneLabel::from_abbreviation("\u{1b}[2J", -3_600).as_str(), "-0100");
    assert_eq!(ZoneLabel::from_abbreviation("ABCDEFGHIJK", 0).as_str(), "+0000");
    assert_eq!(ZoneLabel::from_abbreviation("PDT", -25_200).as_str(), "PDT");
}

#[test]
fn a_pinned_zone_replaces_the_machines_and_is_restored_afterwards() {
    let outer = pin_zone(Zone::utc());
    {
        let _inner = pin_zone(zone("IST-5:30"));
        assert_eq!(
            LocalReading::at(NOVEMBER_2023).unwrap().to_string(),
            "2023-11-15 03:44:20.000 IST"
        );
    }
    assert_eq!(
        LocalReading::at(NOVEMBER_2023).unwrap().to_string(),
        "2023-11-14 22:14:20.000 UTC"
    );
    drop(outer);
}

#[test]
fn a_session_list_timestamp_includes_milliseconds_and_the_zone() {
    let _zone = pin_zone(Zone::utc());
    assert_eq!(format_session_list_timestamp(2), "1970-01-01 00:00:00.002 UTC");
    assert_eq!(
        format_session_list_timestamp(1_622_924_906_789),
        "2021-06-05 20:28:26.789 UTC"
    );
}

#[test]
fn a_session_list_timestamp_outside_the_supported_range_is_unknown() {
    let _zone = pin_zone(Zone::utc());
    assert_eq!(format_session_list_timestamp(-1), "unknown");
    assert_eq!(format_session_list_timestamp(MAX_TIMESTAMP_MS + 1), "unknown");
}
