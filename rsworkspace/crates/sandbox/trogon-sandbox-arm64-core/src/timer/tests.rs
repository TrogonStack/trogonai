use crate::timer_state::Timer;

#[test]
fn timer_status_compares_the_unsigned_counter_even_while_masked() {
    let timer = Timer {
        compare: u64::MAX,
        control: 3,
    };
    assert_eq!(timer.status(0), 3);
    assert_eq!(timer.status(u64::MAX), 7);
}
