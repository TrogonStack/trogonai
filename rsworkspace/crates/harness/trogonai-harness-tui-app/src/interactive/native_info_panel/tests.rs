//! Tests for the native info panel.

use super::*;

#[test]
fn scrolling_stops_at_the_last_line_the_footer_can_reach() {
    let mut panel = NativeInfoPanel::default();
    panel.open(InfoPanel::new("Status", Vec::new()));
    for _ in 0..50 {
        panel.step(MenuStep::Next, 20, 30);
    }
    assert_eq!(panel.scroll(), Window::max_scroll(20, 12));
    for _ in 0..50 {
        panel.step(MenuStep::Previous, 20, 30);
    }
    assert_eq!(panel.scroll(), 0);
}

#[test]
fn closing_forgets_the_scroll() {
    let mut panel = NativeInfoPanel::default();
    panel.open(InfoPanel::new("Status", Vec::new()));
    panel.step(MenuStep::Next, 20, 30);
    panel.close();
    assert!(!panel.is_open());
    assert_eq!(panel.scroll(), 0);
}
