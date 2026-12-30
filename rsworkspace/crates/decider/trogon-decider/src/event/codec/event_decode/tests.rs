use super::*;

#[test]
fn event_data_new_borrows_event_type_and_payload() {
    let payload = [1, 2, 3];
    let event = EventData::new("test.event", &payload);

    assert_eq!(event.event_type, "test.event");
    assert_eq!(event.payload, payload);
}
