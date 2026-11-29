//! A reply shown while the agent is still writing it.
//!
//! Without it a long turn shows a typing indicator for minutes and then a wall
//! of text. Instead, every so often the text so far is put in front of the
//! user: the first chunk is sent, then edited as it grows, and once a chunk is
//! full the next one is sent beside it. Showing is convergent, not
//! incremental: each call brings the messages up to the text it is given, so a
//! failed or skipped edit is simply corrected by the next one, and the last
//! call, with the finished reply, leaves exactly what a reply sent in one go
//! would have.

#[cfg(test)]
mod tests;

use crate::pipeline::EditText;

/// The messages a reply occupies so far, each with the text it shows.
pub(crate) struct LiveReply<M> {
    shown: Vec<(M, String)>,
}

impl<M> LiveReply<M> {
    pub(crate) fn new() -> Self {
        Self { shown: Vec::new() }
    }

    /// Whether anything of the reply has reached the user yet.
    pub(crate) fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    /// Bring what the user sees up to `text`: chunks already showing it are
    /// left alone, chunks that changed are edited, and chunks that are new are
    /// sent. Stops at the first failure, leaving everything before it shown.
    pub(crate) async fn show<T, O>(&mut self, outbound: &O, to: T, text: &str) -> Result<(), O::Error>
    where
        T: Copy,
        O: EditText<T, Message = M>,
    {
        for (index, chunk) in outbound.chunks(text).into_iter().enumerate() {
            match self.shown.get_mut(index) {
                Some((_, shown)) if shown == chunk => {}
                Some((sent, shown)) => {
                    outbound.edit_text(to, sent, chunk).await?;
                    chunk.clone_into(shown);
                }
                None => {
                    let sent = outbound.send_text(to, chunk).await?;
                    self.shown.push((sent, chunk.to_string()));
                }
            }
        }
        Ok(())
    }
}
