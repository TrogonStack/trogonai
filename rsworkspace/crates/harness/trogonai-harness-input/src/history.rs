//! What an edit undoes, and how much of that is worth keeping.

pub use crate::constants::{MAX_ENTRIES, MAX_RETAINED_BYTES};

/// Where the cursor stood on either side of an edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSpan {
    before: usize,
    after: usize,
}

impl CursorSpan {
    /// Takes the offsets the cursor moved between.
    #[must_use]
    pub const fn new(before: usize, after: usize) -> Self {
        Self { before, after }
    }

    /// Where the cursor stood before the edit.
    #[must_use]
    pub const fn before(self) -> usize {
        self.before
    }

    /// Where the cursor stood after it.
    #[must_use]
    pub const fn after(self) -> usize {
        self.after
    }

    /// The same movement, walked the other way.
    #[must_use]
    pub const fn reversed(self) -> Self {
        Self {
            before: self.after,
            after: self.before,
        }
    }
}

/// One edit, as the two texts it exchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    start: usize,
    removed: String,
    inserted: String,
    cursor: CursorSpan,
}

impl Edit {
    /// Takes what an edit exchanged at `start`.
    #[must_use]
    pub fn new(start: usize, removed: impl Into<String>, inserted: impl Into<String>, cursor: CursorSpan) -> Self {
        Self {
            start,
            removed: removed.into(),
            inserted: inserted.into(),
            cursor,
        }
    }

    /// The offset the exchange happened at.
    #[must_use]
    pub const fn start(&self) -> usize {
        self.start
    }

    /// The text the edit took out, which undoing puts back.
    #[must_use]
    pub fn removed(&self) -> &str {
        &self.removed
    }

    /// The text the edit put in, which undoing takes out.
    #[must_use]
    pub fn inserted(&self) -> &str {
        &self.inserted
    }

    /// Where the cursor stood on either side.
    #[must_use]
    pub const fn cursor(&self) -> CursorSpan {
        self.cursor
    }

    /// How much text this edit costs the history.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.removed.len().saturating_add(self.inserted.len())
    }
}

/// The edits a field can walk back, and the ones it can walk forward again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditHistory {
    undone: Vec<Edit>,
    redone: Vec<Edit>,
    retained: usize,
}

impl EditHistory {
    /// A field nothing has been typed into yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            undone: Vec::new(),
            redone: Vec::new(),
            retained: 0,
        }
    }

    /// Remembers an edit, dropping the oldest ones to stay within the caps.
    ///
    /// An edit too large to remember clears the history instead, exactly as
    /// [`Self::clear`] would: what cannot be walked back must not look walkable.
    pub fn record(&mut self, edit: Edit) {
        if edit.retained_bytes() > MAX_RETAINED_BYTES {
            self.clear();
            return;
        }
        self.drop_redone();
        self.retained = self.retained.saturating_add(edit.retained_bytes());
        self.undone.push(edit);
        while self.undone.len() > MAX_ENTRIES || self.retained > MAX_RETAINED_BYTES {
            let dropped = self.undone.remove(0);
            self.retained = self.retained.saturating_sub(dropped.retained_bytes());
        }
    }

    /// Forgets every edit, in both directions.
    ///
    /// This is what a caller reaches for when the text changed underneath the
    /// history: a draft recalled from elsewhere, or a field reused for something
    /// unrelated.
    pub fn clear(&mut self) {
        self.undone.clear();
        self.redone.clear();
        self.retained = 0;
    }

    /// The edit an undo would walk back, without walking it.
    #[must_use]
    pub fn next_undo(&self) -> Option<&Edit> {
        self.undone.last()
    }

    /// The edit a redo would walk forward, without walking it.
    #[must_use]
    pub fn next_redo(&self) -> Option<&Edit> {
        self.redone.last()
    }

    /// Walks the most recent edit back, and hands it over to be applied.
    pub fn undo(&mut self) -> Option<&Edit> {
        let edit = self.undone.pop()?;
        self.redone.push(edit);
        self.redone.last()
    }

    /// Walks the most recently undone edit forward again.
    pub fn redo(&mut self) -> Option<&Edit> {
        let edit = self.redone.pop()?;
        self.undone.push(edit);
        self.undone.last()
    }

    /// How much removed and inserted text the history is holding on to.
    #[must_use]
    pub const fn retained_bytes(&self) -> usize {
        self.retained
    }

    /// How many edits can still be walked back.
    #[must_use]
    pub const fn undo_depth(&self) -> usize {
        self.undone.len()
    }

    fn drop_redone(&mut self) {
        for edit in self.redone.drain(..) {
            self.retained = self.retained.saturating_sub(edit.retained_bytes());
        }
    }
}

#[cfg(test)]
mod tests;
