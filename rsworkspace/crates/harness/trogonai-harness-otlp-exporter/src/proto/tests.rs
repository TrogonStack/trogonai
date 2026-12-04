use super::*;

#[test]
fn a_varint_spills_into_as_many_bytes_as_its_bits_need() {
    let mut writer = Writer::new();
    writer.varint(1, 300);

    assert_eq!(writer.finish(), [0x08, 0xac, 0x02]);
}

#[test]
fn a_partial_success_is_read_back_as_its_rejected_count() {
    let mut partial = Writer::new();
    partial.varint(1, 7);
    partial.string(2, "too many attributes");
    let mut response = Writer::new();
    response.message(1, partial);

    assert_eq!(rejected_count(&response.finish()), 7);
}

#[test]
fn an_empty_or_unreadable_response_rejects_nothing() {
    assert_eq!(rejected_count(&[]), 0);
    assert_eq!(rejected_count(&[0x0a, 0x00]), 0);
    assert_eq!(rejected_count(&[0x0a, 0xff]), 0);
}
