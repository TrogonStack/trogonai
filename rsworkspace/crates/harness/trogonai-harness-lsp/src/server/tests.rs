use super::*;

#[test]
fn restarts_back_off_from_one_second_to_at_most_thirty() {
    let delays: Vec<u64> = (1..=7).map(|n| restart_delay(n).as_secs()).collect();
    assert_eq!(delays, vec![1, 2, 4, 8, 16, 30, 30]);
}
