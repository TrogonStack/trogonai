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

fn progress(text: &str, status: Option<&str>) -> crate::Progress {
    crate::Progress {
        text: text.to_string(),
        status: status.map(str::to_string),
    }
}

/// The status line rides in the messages already showing, and is left out
/// where it would spill into a message of its own, which could never be
/// taken back once the tool finished.
#[tokio::test]
async fn a_status_line_is_shown_only_where_it_fits() {
    let platform = Platform::default();
    let mut reply = LiveReply::new();
    reply
        .show_progress(&platform, (), &progress("", Some("w")))
        .await
        .expect("shown");
    reply
        .show_progress(&platform, (), &progress("ab", Some("w")))
        .await
        .expect("shown");
    assert_eq!(
        *platform.calls.borrow(),
        ["send w", "edit 0 ab"],
        "\"ab\\n\\nw\" would need a second message, so the text shows alone"
    );
    reply
        .show_progress(&platform, (), &progress("ab", None))
        .await
        .expect("shown");
    assert_eq!(platform.calls.borrow().len(), 2, "nothing left to take back");
}

/// A closing note goes after the text, not after a status line that would
/// make a stopped turn look like it is still working.
#[tokio::test]
async fn a_closing_note_follows_the_text_not_the_status_line() {
    let platform = Platform::default();
    let mut reply = LiveReply::new();
    reply
        .show_progress(&platform, (), &progress("", Some("w")))
        .await
        .expect("shown");
    reply.mark(&platform, (), "!").await;
    assert_eq!(platform.calls.borrow().last().map(String::as_str), Some("edit 0 !"));
}

/// A retry may answer with less than the attempt before it showed, leaving that
/// attempt's later messages as they were, so the status line comes off first.
#[tokio::test]
async fn a_dropped_status_line_is_not_left_in_a_message_the_retry_never_reaches() {
    let platform = Platform::default();
    let mut reply = LiveReply::new();
    reply
        .show_progress(&platform, (), &progress("abcde", Some("w")))
        .await
        .expect("shown");
    reply.drop_status(&platform, ()).await;
    reply.show(&platform, (), "xy").await.expect("shown");
    assert_eq!(
        *platform.calls.borrow(),
        ["send abcd", "send e\n\nw", "edit 1 e", "edit 0 xy"]
    );
}

/// A status line showing alone has no text to fall back to, and stays until
/// the retry replaces it.
#[tokio::test]
async fn a_status_line_showing_alone_is_not_dropped() {
    let platform = Platform::default();
    let mut reply = LiveReply::new();
    reply
        .show_progress(&platform, (), &progress("", Some("w")))
        .await
        .expect("shown");
    reply.drop_status(&platform, ()).await;
    assert_eq!(*platform.calls.borrow(), ["send w"]);
}

/// Dropping the line is best effort: the retry goes ahead whatever the
/// platform says.
#[tokio::test]
async fn a_status_line_the_platform_will_not_drop_does_not_stop_the_retry() {
    let mut platform = Platform::default();
    let mut reply = LiveReply::new();
    reply
        .show_progress(&platform, (), &progress("a", Some("w")))
        .await
        .expect("shown");
    platform.fail_edits = true;
    reply.drop_status(&platform, ()).await;
    platform.fail_edits = false;
    reply.show(&platform, (), "ab").await.expect("shown");
    assert_eq!(*platform.calls.borrow(), ["send a\n\nw", "edit 0 ab"]);
}

/// A retry's status line keeps to the messages its own text fills: one a
/// longer attempt before it left could keep the line after a short answer.
#[tokio::test]
async fn a_retrys_status_line_does_not_spill_into_an_earlier_attempts_message() {
    let platform = Platform::default();
    let mut reply = LiveReply::new();
    reply.show(&platform, (), "abcde").await.expect("shown");
    reply
        .show_progress(&platform, (), &progress("xy", Some("w")))
        .await
        .expect("shown");
    assert_eq!(*platform.calls.borrow(), ["send abcd", "send e", "edit 0 xy"]);
}
