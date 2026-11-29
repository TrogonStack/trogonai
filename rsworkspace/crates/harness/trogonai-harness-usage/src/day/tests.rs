use super::*;

#[test]
fn months_start_on_the_first_and_roll_into_the_next_year() {
    let oct_11 = UtcDay::of(UnixMillis::new(1_791_676_800_000));
    let oct_1 = oct_11.month_start();
    assert_eq!(
        oct_1.month_day(),
        MonthDay {
            year: 2026,
            month: 10,
            day: 1
        }
    );
    assert_eq!(oct_1.month_start(), oct_1);
    assert_eq!(
        oct_11.next_month_start().month_day(),
        MonthDay {
            year: 2026,
            month: 11,
            day: 1
        }
    );
    assert_eq!(
        oct_11.plus(60).next_month_start().month_day(),
        MonthDay {
            year: 2027,
            month: 1,
            day: 1
        }
    );
    assert_eq!(
        UtcDay::of(UnixMillis::new(1_833_062_400_000))
            .next_month_start()
            .month_day(),
        MonthDay {
            year: 2028,
            month: 3,
            day: 1
        }
    );
    assert_eq!(oct_11.to_string(), "2026-10-11");
}

#[test]
fn dates_read_back_as_the_day_they_name() {
    assert_eq!(parse_date("2000-02-29"), Some(UtcDay::new(11016)));
    assert_eq!(parse_date("2026-10-11"), Some(UtcDay::new(20737)));
    assert_eq!(UtcDay::civil(2025, 5, 1), UtcDay::new(20209));
    for bad in ["2026-13-01", "2026-10-1", "2026/10/11", "2026-10-00", "abcd-10-11"] {
        assert_eq!(parse_date(bad), None, "{bad}");
    }
}
