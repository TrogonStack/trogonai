use super::*;

#[test]
fn a_receipt_keeps_its_five_counts_and_never_a_charge() {
    let reply = ReplyUsage {
        id: EventIdentifier::from_bytes([7; 16]),
        usage: ProviderUsage {
            input_tokens: Some(10),
            output_tokens: Some(2),
            charged_micros: Some(4_120),
            ..ProviderUsage::default()
        },
    };
    let json = reply.json();
    let usage = json["usage"].as_object().expect("an object");
    assert_eq!(usage.len(), 5, "{json}");
    assert!(!usage.contains_key("charged_micros"));
    let read = ReplyUsage::parse(&json).expect("the receipt reads back");
    assert_eq!(read.usage, reply.usage.without_charge());
}
