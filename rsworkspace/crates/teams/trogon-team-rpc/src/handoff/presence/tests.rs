use super::history_capacity;
use trogon_peer_service::MAX_HISTORY_EVENTS;

#[test]
fn history_warning_reserves_no_capacity_and_counts_only_remaining_events() {
    assert_eq!(history_capacity(0), "available");
    assert_eq!(history_capacity(MAX_HISTORY_EVENTS - 129), "available");
    assert_eq!(history_capacity(MAX_HISTORY_EVENTS - 128), "low");
    assert_eq!(history_capacity(MAX_HISTORY_EVENTS - 1), "low");
    assert_eq!(history_capacity(MAX_HISTORY_EVENTS), "exhausted");
}
