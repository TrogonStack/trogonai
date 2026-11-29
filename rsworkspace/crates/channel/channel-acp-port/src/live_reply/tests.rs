use super::LiveReply;
use crate::pipeline::{EditText, SendText};
use std::cell::RefCell;
use std::time::Duration;

/// A platform whose messages hold four characters, recording what it was asked
/// to do. A message is named by the order it was sent in.
#[derive(Default)]
struct Platform {
    calls: RefCell<Vec<String>>,
    fail_edits: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("refused")]
struct Refused;

impl SendText<()> for Platform {
    type Error = Refused;
    type Message = usize;

    async fn send_text(&self, _to: (), text: &str) -> Result<Self::Message, Self::Error> {
        let mut calls = self.calls.borrow_mut();
        calls.push(format!("send {text}"));
        Ok(calls.iter().filter(|call| call.starts_with("send")).count() - 1)
    }

    fn chunks<'t>(&self, text: &'t str) -> Vec<&'t str> {
        crate::chunk_utf16(text, 4)
    }
}

impl EditText<()> for Platform {
    type Edited = ();

    async fn edit_text(&self, _to: (), sent: &usize, text: &str) -> Result<Self::Edited, Self::Error> {
        if self.fail_edits {
            return Err(Refused);
        }
        self.calls.borrow_mut().push(format!("edit {sent} {text}"));
        Ok(())
    }

    fn edit_interval(&self) -> Duration {
        Duration::ZERO
    }
}

#[tokio::test]
async fn a_growing_reply_is_sent_once_then_edited_and_overflows_into_new_messages() {
    let platform = Platform::default();
    let mut reply = LiveReply::new();
    assert!(reply.is_empty());

    reply.show(&platform, (), "ab").await.expect("shown");
    reply.show(&platform, (), "abcd").await.expect("shown");
    reply
        .show(&platform, (), "abcd")
        .await
        .expect("an unchanged reply touches nothing");
    reply.show(&platform, (), "abcdefghij").await.expect("shown");

    assert!(!reply.is_empty());
    assert_eq!(
        *platform.calls.borrow(),
        ["send ab", "edit 0 abcd", "send efgh", "send ij"],
        "the first message grows until full, and the rest goes into new ones"
    );
}

/// A failed edit is not remembered as shown, so the next call, and above all
/// the final one, puts the right text there anyway.
#[tokio::test]
async fn a_failed_edit_is_corrected_by_the_next_show() {
    let mut platform = Platform::default();
    let mut reply = LiveReply::new();
    reply.show(&platform, (), "ab").await.expect("shown");

    platform.fail_edits = true;
    assert!(reply.show(&platform, (), "abc").await.is_err());
    platform.fail_edits = false;
    reply.show(&platform, (), "abcd").await.expect("shown");

    assert_eq!(*platform.calls.borrow(), ["send ab", "edit 0 abcd"]);
}
