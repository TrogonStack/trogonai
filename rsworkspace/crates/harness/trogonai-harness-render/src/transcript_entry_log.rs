//! The retained transcript entries and the bookkeeping derived from them.
//!
//! Retention, painting and source preparation used to recompute an id set, a
//! byte total and id lookups by scanning every entry, on every streamed chunk.
//! That made each append cost O(transcript). `EntryLog` is the only owner of
//! the entry list, so it can keep those values current as entries change and
//! answer them in O(1).

use std::ops::{Deref, DerefMut};

use std::collections::HashMap;

use crate::transcript_blocks::{AssistantTurnSegments, TranscriptEntry};

/// Ordered transcript entries with a maintained byte total and id index.
///
/// Entries are not guaranteed to be in id order: a visual epoch reset puts the
/// newest welcome entry first, and pinned tool status can move to the end. The
/// index therefore maps each id to its position instead of relying on order.
///
/// Ids are normally unique, but callers have always resolved an id to its first
/// matching entry, so the index keeps the first position when an id repeats.
#[derive(Clone, Debug, Default)]
pub struct EntryLog {
    entries: Vec<TranscriptEntry>,
    retained_bytes: usize,
    positions: HashMap<u32, usize>,
    reshape_generation: u64,
}

impl EntryLog {
    /// Creates an empty log.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a log from existing entries.
    #[must_use]
    pub fn from_vec(entries: Vec<TranscriptEntry>) -> Self {
        let mut log = Self {
            entries,
            ..Self::default()
        };
        log.rebuild_positions();
        log.retained_bytes = log.entries.iter().map(entry_retained_bytes).sum();
        log
    }

    /// The entries in transcript order.
    #[must_use]
    pub fn as_slice(&self) -> &[TranscriptEntry] {
        &self.entries
    }

    /// Sum of `entry_retained_bytes` over every entry, kept current.
    #[must_use]
    pub const fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    /// Advances whenever an entry id leaves the log or entries shift position.
    ///
    /// Appends never move it. Retention only finds orphaned blocks or newly
    /// adjacent pruned ranges after a reshape, so a pass can skip that work
    /// when this has not moved since the last pass.
    #[must_use]
    pub const fn reshape_generation(&self) -> u64 {
        self.reshape_generation
    }

    /// Position of the first entry with `id`.
    #[must_use]
    pub fn index_of(&self, id: u32) -> Option<usize> {
        self.positions.get(&id).copied()
    }

    /// Position of the first raw-bytes entry with `id`.
    ///
    /// The index answers this directly unless a non-raw entry claimed the id
    /// first, which only a repeated id can cause; that case falls back to a scan.
    #[must_use]
    pub fn raw_index_of(&self, id: u32) -> Option<usize> {
        let is_raw = |entry: &TranscriptEntry| matches!(entry, TranscriptEntry::RawBytes { id: entry_id, .. } if *entry_id == id);
        let first = self.index_of(id)?;
        if is_raw(&self.entries[first]) {
            return Some(first);
        }
        self.entries[first..]
            .iter()
            .position(is_raw)
            .map(|offset| first + offset)
    }

    /// Position of the last entry with `id`.
    ///
    /// With unique ids the first match is also the last, so the index answers
    /// it; only a log holding a repeated id pays for the reverse scan.
    #[must_use]
    pub fn last_index_of(&self, id: u32) -> Option<usize> {
        if self.ids_are_unique() {
            return self.index_of(id);
        }
        self.entries.iter().rposition(|entry| entry.id() == id)
    }

    /// Whether an entry with `id` is retained.
    #[must_use]
    pub fn contains_id(&self, id: u32) -> bool {
        self.positions.contains_key(&id)
    }

    /// Reserves capacity for `additional` more entries.
    pub fn reserve(&mut self, additional: usize) {
        self.entries.reserve(additional);
        self.positions.reserve(additional);
    }

    /// Appends an entry.
    pub fn push(&mut self, entry: TranscriptEntry) {
        self.retained_bytes += entry_retained_bytes(&entry);
        self.positions.entry(entry.id()).or_insert(self.entries.len());
        self.entries.push(entry);
    }

    /// Inserts an entry at `index`, shifting later entries.
    pub fn insert(&mut self, index: usize, entry: TranscriptEntry) {
        self.retained_bytes += entry_retained_bytes(&entry);
        let shiftable = self.ids_are_unique() && !self.positions.contains_key(&entry.id());
        self.entries.insert(index, entry);
        if shiftable {
            self.reindex_unique_from(index);
        } else {
            self.rebuild_positions();
        }
        self.reshape_generation += 1;
    }

    /// Removes and returns the entry at `index`.
    pub fn remove(&mut self, index: usize) -> TranscriptEntry {
        let shiftable = self.ids_are_unique();
        let entry = self.entries.remove(index);
        self.retained_bytes -= entry_retained_bytes(&entry);
        if shiftable {
            self.positions.remove(&entry.id());
            self.reindex_unique_from(index);
        } else {
            self.rebuild_positions();
        }
        self.reshape_generation += 1;
        entry
    }

    /// Keeps only the entries `keep` accepts.
    pub fn retain(&mut self, mut keep: impl FnMut(&TranscriptEntry) -> bool) {
        let before = self.entries.len();
        let mut removed_bytes = 0;
        self.entries.retain(|entry| {
            let kept = keep(entry);
            if !kept {
                removed_bytes += entry_retained_bytes(entry);
            }
            kept
        });
        if self.entries.len() != before {
            self.retained_bytes -= removed_bytes;
            self.rebuild_positions();
            self.reshape_generation += 1;
        }
    }

    /// Removes every entry.
    pub fn clear(&mut self) {
        if !self.entries.is_empty() {
            self.reshape_generation += 1;
        }
        self.entries.clear();
        self.positions.clear();
        self.retained_bytes = 0;
    }

    /// Replaces every entry with `entries`.
    pub fn replace_all(&mut self, entries: Vec<TranscriptEntry>) {
        let generation = self.reshape_generation + 1;
        *self = Self::from_vec(entries);
        self.reshape_generation = generation;
    }

    /// Exchanges contents with `other`; both count as having lost ids.
    pub fn swap_contents(&mut self, other: &mut Self) {
        let mine = self.reshape_generation.max(other.reshape_generation) + 1;
        std::mem::swap(self, other);
        self.reshape_generation = mine;
        other.reshape_generation = mine;
    }

    /// Replaces the entry at `index` and returns the previous one.
    pub fn replace(&mut self, index: usize, entry: TranscriptEntry) -> TranscriptEntry {
        let previous = std::mem::replace(&mut self.entries[index], entry);
        self.account_change(index, previous.id(), entry_retained_bytes(&previous));
        previous
    }

    /// Edits the entry at `index` in place, keeping the totals current.
    pub fn update<R>(&mut self, index: usize, edit: impl FnOnce(&mut TranscriptEntry) -> R) -> R {
        let entry = &mut self.entries[index];
        let (id, bytes) = (entry.id(), entry_retained_bytes(entry));
        let result = edit(entry);
        self.account_change(index, id, bytes);
        result
    }

    /// Edits the final entry in place, if there is one.
    pub fn update_last<R>(&mut self, edit: impl FnOnce(&mut TranscriptEntry) -> R) -> Option<R> {
        let index = self.entries.len().checked_sub(1)?;
        Some(self.update(index, edit))
    }

    /// Edits every entry in place.
    pub fn update_all(&mut self, mut edit: impl FnMut(&mut TranscriptEntry)) {
        for index in 0..self.entries.len() {
            self.update(index, &mut edit);
        }
    }

    /// Mutable access to the entry at `index`; totals are settled on drop.
    pub fn get_mut(&mut self, index: usize) -> EntryMut<'_> {
        let entry = &self.entries[index];
        EntryMut {
            previous_id: entry.id(),
            previous_bytes: entry_retained_bytes(entry),
            log: self,
            index,
        }
    }

    /// Mutable access to the final entry, if there is one.
    pub fn last_mut(&mut self) -> Option<EntryMut<'_>> {
        let index = self.entries.len().checked_sub(1)?;
        Some(self.get_mut(index))
    }

    /// Mutable access to the assistant text of the entry at `index`.
    pub fn assistant_segments_mut(&mut self, index: usize) -> Option<AssistantSegmentsMut<'_>> {
        matches!(self.entries[index], TranscriptEntry::AssistantTurn { .. }).then(|| AssistantSegmentsMut {
            entry: self.get_mut(index),
        })
    }

    fn account_change(&mut self, index: usize, previous_id: u32, previous_bytes: usize) {
        let entry = &self.entries[index];
        self.retained_bytes = self.retained_bytes - previous_bytes + entry_retained_bytes(entry);
        let id = entry.id();
        if id != previous_id {
            self.rebuild_positions();
            self.reshape_generation += 1;
        }
    }

    fn ids_are_unique(&self) -> bool {
        self.positions.len() == self.entries.len()
    }

    // With unique ids every position from `start` on just shifted, so only
    // that suffix needs rewriting; this costs what the Vec shift itself costs.
    fn reindex_unique_from(&mut self, start: usize) {
        for index in start..self.entries.len() {
            self.positions.insert(self.entries[index].id(), index);
        }
    }

    fn rebuild_positions(&mut self) {
        self.positions.clear();
        for (index, entry) in self.entries.iter().enumerate() {
            self.positions.entry(entry.id()).or_insert(index);
        }
    }
}

/// A mutable borrow of one entry that settles the log's totals when dropped.
#[derive(Debug)]
pub struct EntryMut<'a> {
    log: &'a mut EntryLog,
    index: usize,
    previous_id: u32,
    previous_bytes: usize,
}

impl Deref for EntryMut<'_> {
    type Target = TranscriptEntry;

    fn deref(&self) -> &TranscriptEntry {
        &self.log.entries[self.index]
    }
}

impl DerefMut for EntryMut<'_> {
    fn deref_mut(&mut self) -> &mut TranscriptEntry {
        &mut self.log.entries[self.index]
    }
}

impl Drop for EntryMut<'_> {
    fn drop(&mut self) {
        self.log
            .account_change(self.index, self.previous_id, self.previous_bytes);
    }
}

/// A mutable borrow of one assistant turn's text that settles totals on drop.
#[derive(Debug)]
pub struct AssistantSegmentsMut<'a> {
    entry: EntryMut<'a>,
}

impl Deref for AssistantSegmentsMut<'_> {
    type Target = AssistantTurnSegments;

    fn deref(&self) -> &AssistantTurnSegments {
        match &*self.entry {
            TranscriptEntry::AssistantTurn { segments, .. } => segments,
            _ => unreachable!("constructed only for assistant turns"),
        }
    }
}

impl DerefMut for AssistantSegmentsMut<'_> {
    fn deref_mut(&mut self) -> &mut AssistantTurnSegments {
        match &mut *self.entry {
            TranscriptEntry::AssistantTurn { segments, .. } => segments,
            _ => unreachable!("constructed only for assistant turns"),
        }
    }
}

impl Deref for EntryLog {
    type Target = [TranscriptEntry];

    fn deref(&self) -> &[TranscriptEntry] {
        &self.entries
    }
}

impl PartialEq for EntryLog {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl Eq for EntryLog {}

impl From<Vec<TranscriptEntry>> for EntryLog {
    fn from(entries: Vec<TranscriptEntry>) -> Self {
        Self::from_vec(entries)
    }
}

impl FromIterator<TranscriptEntry> for EntryLog {
    fn from_iter<I: IntoIterator<Item = TranscriptEntry>>(entries: I) -> Self {
        Self::from_vec(entries.into_iter().collect())
    }
}

impl<'a> IntoIterator for &'a EntryLog {
    type Item = &'a TranscriptEntry;
    type IntoIter = std::slice::Iter<'a, TranscriptEntry>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

/// Bytes an entry contributes to the structured retention budget.
pub(crate) fn entry_retained_bytes(entry: &TranscriptEntry) -> usize {
    match entry {
        TranscriptEntry::RawBytes { bytes, .. } => bytes.len(),
        TranscriptEntry::SemanticNotice { topic, body, .. } => topic.len() + body.len(),
        TranscriptEntry::UserTurn { turn, skill_tokens, .. } => {
            turn.text.len()
                + turn
                    .images
                    .iter()
                    .map(|image| image.path.len() + image.media_type.len())
                    .sum::<usize>()
                + skill_tokens
                    .iter()
                    .map(|token| token.name().len() + token.path().as_os_str().as_encoded_bytes().len())
                    .sum::<usize>()
        }
        TranscriptEntry::AssistantTurn { segments, .. } => segments.text.len(),
        TranscriptEntry::AssistantTable { table, .. } => {
            std::mem::size_of_val(table.alignments.as_slice())
                + table
                    .rows
                    .iter()
                    .flat_map(|row| &row.cells)
                    .map(String::len)
                    .sum::<usize>()
        }
        TranscriptEntry::AssistantCodeBlock { block, .. } => block.language.len() + block.code.len(),
        TranscriptEntry::AssistantThematicRule { .. } => 0,
    }
}
