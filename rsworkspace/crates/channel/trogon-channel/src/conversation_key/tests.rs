use super::ConversationKey;
use crate::endpoint::Endpoint;
use crate::thread_ref::ThreadRef;

fn endpoint() -> Endpoint {
    Endpoint::new("slack", "mybot", "C0CHAN").expect("endpoint")
}

#[test]
fn a_chat_without_threads_keeps_its_endpoints_key() {
    let key = ConversationKey::new(endpoint(), None);
    assert_eq!(key.kv_key(), endpoint().kv_key(), "nothing already stored moves");
}

#[test]
fn each_thread_is_keyed_apart_from_its_chat_and_from_other_threads() {
    let first = ConversationKey::new(endpoint(), Some(ThreadRef::new("1").expect("thread")));
    let second = ConversationKey::new(endpoint(), Some(ThreadRef::new("2").expect("thread")));
    assert_eq!(first.kv_key(), "slack.mybot.C0CHAN.1");
    assert_ne!(first, second);
    assert_ne!(first.kv_key(), ConversationKey::new(endpoint(), None).kv_key());
}
