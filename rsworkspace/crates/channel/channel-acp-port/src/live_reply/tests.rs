use super::LiveReply;
use crate::outbound::{EditText, SendText};
use std::cell::{Cell, RefCell};
use std::time::Duration;

/// A platform whose messages hold four characters, recording what it was asked
/// to do. A message is named by the order it was sent in.
#[derive(Default)]
struct Platform {
    calls: RefCell<Vec<String>>,
    sends: Cell<usize>,
    fail_edits: bool,
    fail_sends: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("refused")]
struct RefusedError;

impl SendText<()> for Platform {
    type Error = RefusedError;
    type Message = usize;

    async fn send_text(&self, _to: (), text: &str) -> Result<Self::Message, Self::Error> {
        if self.fail_sends {
            return Err(RefusedError);
        }
        self.calls.borrow_mut().push(format!("send {text}"));
        let sent = self.sends.get();
        self.sends.set(sent + 1);
        Ok(sent)
    }

    fn chunks<'t>(&self, text: &'t str) -> Vec<&'t str> {
        crate::chunk_utf16(text, 4)
    }
}

impl EditText<()> for Platform {
    type Edited = ();

    async fn edit_text(&self, _to: (), sent: &usize, text: &str) -> Result<Self::Edited, Self::Error> {
        if self.fail_edits {
            return Err(RefusedError);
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

/// A reply that will not be finished is closed with a note after what it
/// showed, overflowing like any other text; one that showed nothing stays so.
#[tokio::test]
async fn an_unfinished_reply_is_closed_with_a_note_and_an_empty_one_is_left_alone() {
    let platform = Platform::default();
    let mut reply = LiveReply::new();
    reply.mark(&platform, (), "!!").await;
    assert!(platform.calls.borrow().is_empty(), "nothing shown, nothing to mark");

    reply.show(&platform, (), "abc").await.expect("shown");
    reply.mark(&platform, (), "!!").await;
    assert_eq!(*platform.calls.borrow(), ["send abc", "edit 0 abc!", "send !"]);
}

/// A show that fails part way leaves its earlier chunks updated. The note then
/// closes the text that show was bringing in, so it neither rewinds the chunk
/// already updated nor leaves the chunk that failed unmarked.
#[tokio::test]
async fn a_note_after_a_partly_failed_show_closes_the_newer_text() {
    let mut platform = Platform::default();
    let mut reply = LiveReply::new();
    reply.show(&platform, (), "ab").await.expect("shown");

    platform.fail_sends = true;
    assert!(reply.show(&platform, (), "abcdef").await.is_err());
    platform.fail_sends = false;
    reply.mark(&platform, (), "!!").await;

    assert_eq!(*platform.calls.borrow(), ["send ab", "edit 0 abcd", "send ef!!"]);
}
