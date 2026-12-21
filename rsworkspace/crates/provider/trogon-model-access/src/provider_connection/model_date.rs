pub(super) fn valid(year: &str, month: &str, day: &str) -> bool {
    if day.len() != 2
        || month.len() != 2
        || year.len() != 4
        || ![day, month, year]
            .iter()
            .all(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    let (Ok(day), Ok(month), Ok(year)) = (day.parse::<u8>(), month.parse::<u8>(), year.parse::<u16>()) else {
        return false;
    };
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year != 0 && (1..=days).contains(&day)
}
