use super::*;

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
}

#[test]
fn leaving_takes_a_second_press_strictly_inside_the_window() {
    let mut gestures = Gestures::new();
    assert_eq!(gestures.press_ctrl_c_exit(at(100)), Press::Armed);
    assert_eq!(gestures.ctrl_c_exit_armed_at(), Some(at(100)));

    let mut inside = gestures;
    assert_eq!(inside.press_ctrl_c_exit(at(3099)), Press::Activated);
    assert_eq!(inside, gestures);

    let mut on_the_edge = gestures;
    assert_eq!(on_the_edge.press_ctrl_c_exit(at(3100)), Press::Armed);
    assert_eq!(on_the_edge.ctrl_c_exit_armed_at(), Some(at(3100)));
}

#[test]
fn clearing_takes_a_second_press_through_the_edge_of_the_window() {
    let mut gestures = Gestures::new();
    assert_eq!(gestures.press_escape_clear(at(200)), Press::Armed);
    assert_eq!(gestures.escape_clear_armed_at(), Some(at(200)));

    let mut on_the_edge = gestures;
    assert_eq!(on_the_edge.press_escape_clear(at(700)), Press::Activated);
    assert!(!on_the_edge.is_escape_clear_armed());

    let mut outside = gestures;
    assert_eq!(outside.press_escape_clear(at(701)), Press::Armed);
    assert_eq!(outside.escape_clear_armed_at(), Some(at(701)));
}

#[test]
fn interrupting_takes_a_second_press_through_the_edge_of_the_window() {
    let mut gestures = Gestures::new();
    assert_eq!(gestures.press_escape_interrupt(at(200)), Press::Armed);
    assert_eq!(gestures.escape_interrupt_armed_at(), Some(at(200)));

    let mut on_the_edge = gestures;
    assert_eq!(on_the_edge.press_escape_interrupt(at(1200)), Press::Activated);
    assert!(!on_the_edge.is_escape_interrupt_armed());

    let mut outside = gestures;
    assert_eq!(outside.press_escape_interrupt(at(1201)), Press::Armed);
    assert_eq!(outside.escape_interrupt_armed_at(), Some(at(1201)));
}

#[test]
fn a_hint_lapses_exactly_where_its_own_window_ends() {
    let mut armed = Gestures::new();
    armed.press_ctrl_c_exit(at(300));
    let expiring_exit = |now| {
        let mut gestures = armed;
        gestures.expire_ctrl_c_exit(now)
    };
    assert!(!expiring_exit(at(3299)));
    assert!(expiring_exit(at(3300)));
    assert!(!expiring_exit(at(299)));

    let mut armed = Gestures::new();
    armed.press_escape_clear(at(400));
    let expiring_clear = |now| {
        let mut gestures = armed;
        gestures.expire_escape_clear(now)
    };
    assert!(!expiring_clear(at(900)));
    assert!(expiring_clear(at(901)));
    assert!(!expiring_clear(at(399)));

    let mut armed = Gestures::new();
    armed.press_escape_interrupt(at(500));
    let expiring_interrupt = |now| {
        let mut gestures = armed;
        gestures.expire_escape_interrupt(now)
    };
    assert!(!expiring_interrupt(at(1500)));
    assert!(expiring_interrupt(at(1501)));
    assert!(!expiring_interrupt(at(499)));

    assert!(!Gestures::new().expire_ctrl_c_exit(at(1)));
    assert!(!Gestures::new().expire_escape_clear(at(1)));
    assert!(!Gestures::new().expire_escape_interrupt(at(1)));
}

#[test]
fn expiring_every_hint_takes_each_down_where_its_own_window_ends() {
    // The three windows end at 3300, 900 and 1500, so one pass over a growing
    // clock takes the hints down one at a time, in the order their windows
    // lapse, and reports exactly which ones were still showing.
    let mut armed = Gestures::new();
    armed.press_ctrl_c_exit(at(300));
    armed.press_escape_clear(at(400));
    armed.press_escape_interrupt(at(500));

    let at_899 = {
        let mut gestures = armed;
        gestures.expire(at(899));
        gestures
    };
    assert!(at_899.is_ctrl_c_exit_armed());
    assert!(at_899.is_escape_clear_armed());
    assert!(at_899.is_escape_interrupt_armed());

    let at_901 = {
        let mut gestures = armed;
        gestures.expire(at(901));
        gestures
    };
    assert!(at_901.is_ctrl_c_exit_armed());
    assert!(!at_901.is_escape_clear_armed());
    assert!(at_901.is_escape_interrupt_armed());

    let mut lapsed = armed;
    let cleared = lapsed.expire(at(3300));
    assert!(cleared.ctrl_c_exit());
    assert!(cleared.escape_clear());
    assert!(cleared.escape_interrupt());
    assert!(cleared.any());
    assert_eq!(lapsed, Gestures::new());

    let unarmed = Gestures::new().expire(at(3300));
    assert!(!unarmed.any());
}

#[test]
fn taking_hints_down_reports_exactly_what_was_showing() {
    let mut gestures = Gestures::new();
    gestures.press_ctrl_c_exit(at(10));
    gestures.press_escape_clear(at(20));
    let mut all_three = {
        let mut armed = gestures;
        armed.press_escape_interrupt(at(30));
        armed
    };

    let mut one = all_three;
    assert!(one.disarm_escape_clear());
    assert!(one.is_ctrl_c_exit_armed());
    assert!(!one.is_escape_clear_armed());
    assert!(one.is_escape_interrupt_armed());
    assert!(!one.disarm_escape_clear());

    let mut interrupt = all_three;
    assert!(interrupt.disarm_escape_interrupt());
    assert!(interrupt.is_ctrl_c_exit_armed());
    assert!(interrupt.is_escape_clear_armed());
    assert!(!interrupt.is_escape_interrupt_armed());

    let cleared = all_three.reset();
    assert!(cleared.any());
    assert!(cleared.ctrl_c_exit());
    assert!(cleared.escape_clear());
    assert!(cleared.escape_interrupt());
    assert_eq!(all_three, Gestures::new());
    assert!(!Gestures::new().reset().any());
}

#[test]
fn a_clock_that_stepped_backwards_does_not_confirm_anything() {
    let mut gestures = Gestures::new();
    gestures.press_ctrl_c_exit(at(5_000));
    assert_eq!(gestures.press_ctrl_c_exit(at(4_999)), Press::Armed);
    assert_eq!(gestures.ctrl_c_exit_armed_at(), Some(at(4_999)));

    let mut gestures = Gestures::new();
    gestures.press_escape_clear(at(5_000));
    assert_eq!(gestures.press_escape_clear(at(4_999)), Press::Armed);
    assert_eq!(gestures.escape_clear_armed_at(), Some(at(4_999)));

    let mut gestures = Gestures::new();
    gestures.press_escape_interrupt(at(5_000));
    assert_eq!(gestures.press_escape_interrupt(at(4_999)), Press::Armed);
    assert_eq!(gestures.escape_interrupt_armed_at(), Some(at(4_999)));
}
