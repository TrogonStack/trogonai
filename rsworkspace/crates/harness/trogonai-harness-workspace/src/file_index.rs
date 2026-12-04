//! The list of files a person can pick from by typing part of a name.
//!
//! Matching is subsequence matching, and a path is ranked by the best placement
//! of the query in it rather than by the first one a left-to-right scan finds.
//! A placement earns points for each letter, more where a letter starts a word
//! or continues a run, and loses them for the letters it skips, so `stat` ranks
//! `STATUS.md` above `spikes/noisy/clusters-a.toml`. A placement that ends in
//! the file's own name outranks every placement that ends in a folder above
//! it, and one may start in the folder holding the name and finish in the
//! name, so `vercle` finds `vercel-json/clean-urls.mdx`. A query that spells a
//! name up to its extension is as exact as the whole name. The underlined
//! letters are the placement that set the rank, folder letters included, so
//! what is highlighted is why the file is where it is.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet};

use sha2::{Digest, Sha256};
use trogonai_harness_text::width::display_unit_at;
use trogonai_harness_text::{PickerPath, fold, is_terminal_safe};

mod constants;
use constants::{
    BONUS_BOUNDARY, BONUS_BOUNDARY_DELIMITER, BONUS_BOUNDARY_WHITE, BONUS_CAMEL_123, BONUS_CONSECUTIVE,
    BONUS_FIRST_CHAR_MULTIPLIER, BONUS_NON_WORD, MAX_ALIGN_CELLS, NAME_BONUS, RUN_SLOT_BONUS, RUN_SLOT_COUNT,
    SCORE_GAP_EXTENSION, SCORE_GAP_START, SCORE_MATCH,
};
pub use constants::{MAX_INDEXED_FILES, MAX_PATH_LEN, MAX_SEARCH_RESULTS, SHA256_DIGEST_LEN};

/// The digest of a scope root list, in the order the persisted cache keys on.
#[must_use]
pub fn roots_digest(roots: &[impl AsRef<[u8]>]) -> [u8; SHA256_DIGEST_LEN] {
    let mut hasher = Sha256::new();
    for root in roots {
        hasher.update(root.as_ref());
        hasher.update([0]);
    }
    hasher.finalize().into()
}

/// Whether a candidate names a file or a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CandidateKind {
    /// A file.
    File,
    /// A directory.
    Directory,
}

/// A path the index will accept.
///
/// Holding one of these is that answer: a path is here only by being short enough to index,
/// safe to print, writable back into the line somebody is typing, and, when it names a
/// directory, written without the trailing separator that would make the same directory two
/// different entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate<'p> {
    path: PickerPath<'p>,
    kind: CandidateKind,
}

impl<'p> Candidate<'p> {
    /// A candidate the index will take, or nothing if it would not take it.
    #[must_use]
    pub fn new(path: &'p str, kind: CandidateKind) -> Option<Self> {
        if path.is_empty() || path.len() > MAX_PATH_LEN {
            return None;
        }
        if !is_terminal_safe(path.as_bytes()) {
            return None;
        }
        if kind == CandidateKind::Directory && path.ends_with('/') {
            return None;
        }
        Some(Self {
            path: PickerPath::new(path)?,
            kind,
        })
    }

    /// The path itself.
    #[must_use]
    pub const fn path(&self) -> &'p str {
        self.path.as_str()
    }

    /// Whether it names a file or a directory.
    #[must_use]
    pub const fn kind(&self) -> CandidateKind {
        self.kind
    }
}

/// A stretch of a path the query matched.
///
/// Byte offsets into the path rather than character positions, because what
/// reads them is a renderer that underlines part of a string. The stretch is a
/// whole display cluster: a match landing on one character of a cluster
/// underlines the cluster, since underlining half of one draws nothing sensible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchSpan {
    /// Where the stretch starts, in bytes.
    pub byte_start: usize,
    /// Where the stretch ends, in bytes.
    pub byte_end: usize,
}

/// One ranked answer to a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult<'i> {
    /// The path, borrowed from the index.
    pub path: &'i str,
    /// Whether it names a file or a directory.
    pub kind: CandidateKind,
    /// The stretches of the path the query matched, in order.
    pub matched_spans: Vec<MatchSpan>,
}

/// Which of `a`-`z` a path contains, and whether it is ASCII at all.
///
/// The whole point is the rejection: a query can only be a subsequence of a path
/// if every letter in the query appears somewhere in the path, so one `and` per
/// candidate settles most of an index without touching its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct CharMask(u32);

impl CharMask {
    const NON_ASCII: u32 = 1 << 31;

    fn of(bytes: &[u8]) -> Self {
        let mut mask = 0;
        for byte in bytes {
            let lower = byte.to_ascii_lowercase();
            if lower.is_ascii_lowercase() {
                mask |= 1 << (lower - b'a');
            }
        }
        Self(mask)
    }

    const fn covers(self, query: Self) -> bool {
        self.0 & query.0 == query.0
    }

    const fn has_non_ascii(self) -> bool {
        self.0 & Self::NON_ASCII != 0
    }

    const fn with_non_ascii(self) -> Self {
        Self(self.0 | Self::NON_ASCII)
    }
}

/// Where one path sits in the index's buffers, and what is known about it.
#[derive(Debug, Clone, Copy)]
struct Entry {
    start: usize,
    end: usize,
    basename_start: usize,
    mask: CharMask,
    kind: CandidateKind,
}

/// Every path a picker may offer, in the form a query reads fastest.
#[derive(Debug, Clone, Default)]
pub struct FileIndex {
    paths: String,
    lower: String,
    entries: Vec<Entry>,
}

impl FileIndex {
    /// An index of the paths in a NUL- or newline-delimited list.
    #[must_use]
    pub fn from_raw(raw_list: &str) -> Self {
        let separator = if raw_list.contains('\0') { '\0' } else { '\n' };
        Self::build(raw_list.split(separator).filter_map(|raw| {
            let path = if separator == '\n' {
                raw.trim_end_matches('\r')
            } else {
                raw
            };
            Candidate::new(path, CandidateKind::File)
        }))
    }

    /// An index of candidates somebody has already sorted into files and
    /// directories.
    ///
    /// The same path may name a file and a directory and be two candidates; the
    /// same path and kind twice is one candidate, kept where it first appeared.
    #[must_use]
    pub fn from_candidates(candidates: &[Candidate<'_>]) -> Self {
        let mut seen = HashSet::new();
        Self::build(
            candidates
                .iter()
                .filter(|candidate| seen.insert((candidate.path(), candidate.kind())))
                .copied(),
        )
    }

    fn build<'p>(candidates: impl Iterator<Item = Candidate<'p>>) -> Self {
        let mut index = Self::default();
        for candidate in candidates.take(MAX_INDEXED_FILES) {
            let path = candidate.path();
            let start = index.paths.len();
            index.paths.push_str(path);
            index.lower.push_str(&path.to_ascii_lowercase());
            let mut mask = CharMask::of(path.as_bytes());
            if !path.is_ascii() {
                mask = mask.with_non_ascii();
            }
            index.entries.push(Entry {
                start,
                end: start + path.len(),
                basename_start: path.rfind('/').map_or(0, |slash| slash + 1),
                mask,
                kind: candidate.kind(),
            });
        }
        index
    }

    /// How many paths the index holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the index holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the index holds this exact path under this exact kind.
    #[must_use]
    pub fn holds(&self, path: &str, kind: CandidateKind) -> bool {
        self.entries
            .iter()
            .enumerate()
            .any(|(position, entry)| entry.kind == kind && self.path_at(position) == path)
    }

    fn path_at(&self, position: usize) -> &str {
        let entry = self.entries[position];
        &self.paths[entry.start..entry.end]
    }

    fn lower_at(&self, position: usize) -> &str {
        let entry = self.entries[position];
        &self.lower[entry.start..entry.end]
    }

    /// The best `limit` paths for `query`, best first.
    ///
    /// An empty query is not a match of nothing but a request for the start of
    /// the list, which is what a picker shows before anybody has typed. A query
    /// longer than a path may be matches nothing at all.
    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchResult<'_>> {
        if limit == 0 || self.entries.is_empty() || query.len() > MAX_PATH_LEN {
            return Vec::new();
        }
        if query.is_empty() {
            return (0..self.entries.len().min(limit))
                .map(|position| SearchResult {
                    path: self.path_at(position),
                    kind: self.entries[position].kind,
                    matched_spans: Vec::new(),
                })
                .collect();
        }

        let prepared = PreparedQuery::new(query);
        let mut scratch = AlignScratch::default();
        let mut folded = FoldedPath::default();
        self.rank_top(&prepared, limit.min(MAX_SEARCH_RESULTS), &mut scratch)
            .into_iter()
            .map(|position| {
                let entry = self.entries[position];
                let path = self.path_at(position);
                folded.decode(path, entry.basename_start);
                SearchResult {
                    path,
                    kind: entry.kind,
                    matched_spans: folded.matched_spans(path, &prepared.folded, &mut scratch),
                }
            })
            .collect()
    }

    fn rank_top(&self, query: &PreparedQuery, cap: usize, scratch: &mut AlignScratch) -> Vec<usize> {
        let query_mask = query
            .ascii
            .as_ref()
            .map_or_else(CharMask::default, |ascii| CharMask::of(ascii));
        let max_crossing = max_crossing_quality(&query.folded);
        let max_name = max_name_quality(query.folded.len());
        let mut folded = FoldedPath::default();
        let mut best: BinaryHeap<std::cmp::Reverse<Ranked<'_>>> = BinaryHeap::new();

        for (position, entry) in self.entries.iter().enumerate() {
            let path = self.path_at(position);
            let worst = best.peek().filter(|_| best.len() >= cap).map(|worst| worst.0);
            let needed = worst.map_or(Needed::ALL, |worst| Needed::to_beat(worst.score, max_crossing));
            // Once the worst kept result has the best score a non-exact match
            // can reach, only an exact match or a shorter path can still
            // enter, so longer paths are not scored. Once every kept result is
            // exact, only exact matches can enter.
            let length_limit = worst.and_then(|worst| {
                if worst.score.exact_fit {
                    Some(0)
                } else if worst.score.name_fit && worst.score.quality == max_name && worst.score.first_position == 0 {
                    Some(worst.path.len())
                } else {
                    None
                }
            });
            let score = if entry.mask.has_non_ascii() {
                folded.decode(path, entry.basename_start);
                folded.score(path, &query.folded, scratch, needed)
            } else {
                let Some(ascii) = query.ascii.as_deref() else {
                    continue;
                };
                if !entry.mask.covers(query_mask) {
                    continue;
                }
                if let Some(limit) = length_limit {
                    let lower = self.lower_at(position).as_bytes();
                    if lower.len() > limit && !exact_fit(lower, &lower[entry.basename_start..], ascii) {
                        continue;
                    }
                }
                score_ascii(
                    path,
                    self.lower_at(position),
                    entry.basename_start,
                    ascii,
                    scratch,
                    needed,
                )
            };
            let Some(score) = score else {
                continue;
            };
            best.push(std::cmp::Reverse(Ranked { score, path, position }));
            if best.len() > cap {
                best.pop();
            }
        }

        let mut ranked: Vec<Ranked<'_>> = best.into_iter().map(|worst| worst.0).collect();
        ranked.sort_unstable_by(|left, right| right.cmp(left));
        ranked.into_iter().map(|candidate| candidate.position).collect()
    }
}

/// A query in the two forms a candidate might need it in.
#[derive(Debug, Clone)]
struct PreparedQuery {
    folded: Vec<char>,
    ascii: Option<Vec<u8>>,
}

impl PreparedQuery {
    fn new(query: &str) -> Self {
        let folded: Vec<char> = query.chars().map(fold).collect();
        let ascii = folded
            .iter()
            .all(char::is_ascii)
            .then(|| folded.iter().map(|scalar| *scalar as u8).collect());
        Self { folded, ascii }
    }
}

/// A candidate that matched, and how well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ranked<'i> {
    score: MatchScore,
    path: &'i str,
    position: usize,
}

impl Ord for Ranked<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .cmp(&other.score)
            .then_with(|| other.path.len().cmp(&self.path.len()))
            .then_with(|| other.path.cmp(self.path))
            .then_with(|| other.position.cmp(&self.position))
    }
}

impl PartialOrd for Ranked<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Everything the ranking knows about one match, in the order it is consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchScore {
    exact_fit: bool,
    name_fit: bool,
    quality: i32,
    first_position: usize,
}

impl MatchScore {
    const UNRANKED: Self = Self {
        exact_fit: false,
        name_fit: false,
        quality: 0,
        first_position: 0,
    };

    const fn of(exact_fit: bool, placement: Placement) -> Self {
        Self {
            exact_fit,
            name_fit: placement.name_fit,
            quality: placement.alignment.quality,
            first_position: placement.alignment.first_position,
        }
    }
}

impl Ord for MatchScore {
    fn cmp(&self, other: &Self) -> Ordering {
        self.exact_fit
            .cmp(&other.exact_fit)
            .then(self.name_fit.cmp(&other.name_fit))
            .then(self.quality.cmp(&other.quality))
            .then(other.first_position.cmp(&self.first_position))
    }
}

impl PartialOrd for MatchScore {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// How well one basename matched a prepared query.
pub type NameQueryScore = MatchScore;

/// A basename query prepared once and scored many times.
///
/// Path completion scores each directory entry name against the same prepared query, and the
/// picker underlines the letters that matched. The query is owned here rather than passed
/// through caller scratch.
#[derive(Debug, Clone)]
pub struct NameQuery {
    prepared: PreparedQuery,
    ascii_mask: CharMask,
}

impl NameQuery {
    /// Prepares a query, or nothing when it is too long to score.
    #[must_use]
    pub fn new(query: &str) -> Option<Self> {
        if query.len() > MAX_PATH_LEN {
            return None;
        }
        let prepared = PreparedQuery::new(query);
        let ascii_mask = prepared
            .ascii
            .as_ref()
            .map_or_else(CharMask::default, |ascii| CharMask::of(ascii));
        Some(Self { prepared, ascii_mask })
    }

    /// Whether `name` matches and how well.
    #[must_use]
    pub fn score(&self, name: &str) -> Option<NameQueryScore> {
        if name.is_empty() || name.len() > MAX_PATH_LEN {
            return None;
        }
        if self.prepared.folded.is_empty() {
            return Some(MatchScore::UNRANKED);
        }
        let mut scratch = AlignScratch::default();
        if !name.is_ascii() {
            let mut folded = FoldedPath::default();
            folded.decode(name, 0);
            return folded.score(name, &self.prepared.folded, &mut scratch, Needed::ALL);
        }
        let ascii = self.prepared.ascii.as_deref()?;
        if !CharMask::of(name.as_bytes()).covers(self.ascii_mask) {
            return None;
        }
        score_ascii(name, &name.to_ascii_lowercase(), 0, ascii, &mut scratch, Needed::ALL)
    }

    /// Whether `left` should rank ahead of `right`.
    #[must_use]
    pub fn better(&self, left: NameQueryScore, left_path: &str, right: NameQueryScore, right_path: &str) -> bool {
        if !self.prepared.folded.is_empty() {
            if left > right {
                return true;
            }
            if right > left {
                return false;
            }
            if left_path.len() != right_path.len() {
                return left_path.len() < right_path.len();
            }
        }
        left_path < right_path
    }

    /// The stretches of `name` the query matched, for underlining.
    #[must_use]
    pub fn match_spans(&self, name: &str) -> Vec<MatchSpan> {
        if self.prepared.folded.is_empty() {
            return Vec::new();
        }
        let mut folded = FoldedPath::default();
        folded.decode(name, 0);
        folded.matched_spans(name, &self.prepared.folded, &mut AlignScratch::default())
    }
}

/// One element of the text a query is aligned against: a lowercased byte for
/// an ASCII path, a folded character for any other.
trait Symbol: Copy + Eq {
    const SLASH: Self;
    const DOT: Self;
}

impl Symbol for u8 {
    const SLASH: Self = b'/';
    const DOT: Self = b'.';
}

impl Symbol for char {
    const SLASH: Self = '/';
    const DOT: Self = '.';
}

/// What kind of character a byte of the path is, for deciding how much a
/// match landing on it is worth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    White,
    NonWord,
    Delimiter,
    Lower,
    Upper,
    Letter,
    Number,
}

impl CharClass {
    const fn of(byte: u8) -> Self {
        match byte {
            b'a'..=b'z' => Self::Lower,
            b'A'..=b'Z' => Self::Upper,
            b'0'..=b'9' => Self::Number,
            b' ' | b'\t' | b'\n' | b'\r' => Self::White,
            b'/' => Self::Delimiter,
            0x80..=0xff => Self::Letter,
            _ => Self::NonWord,
        }
    }

    const fn is_word(self) -> bool {
        matches!(self, Self::Lower | Self::Upper | Self::Letter | Self::Number)
    }

    fn bonus_after(self, previous: Self) -> i32 {
        if self.is_word() {
            match previous {
                Self::White => return BONUS_BOUNDARY_WHITE,
                Self::Delimiter => return BONUS_BOUNDARY_DELIMITER,
                Self::NonWord => return BONUS_BOUNDARY,
                _ => {}
            }
        }
        if (previous == Self::Lower && self == Self::Upper) || (previous != Self::Number && self == Self::Number) {
            return BONUS_CAMEL_123;
        }
        match self {
            Self::NonWord | Self::Delimiter => BONUS_NON_WORD,
            Self::White => BONUS_BOUNDARY_WHITE,
            _ => 0,
        }
    }
}

/// The text a query is aligned against, with what is needed to score it.
///
/// The symbols are what is compared and the path is what is scored: a bonus
/// depends on the spelling the path was written in, not on its folded form.
#[derive(Debug, Clone, Copy)]
struct AlignText<'t, T> {
    symbols: &'t [T],
    path: &'t str,
    byte_offsets: Option<&'t [usize]>,
    name_start: usize,
}

impl<T: Symbol> AlignText<'_, T> {
    fn bonus_at(&self, position: usize) -> i32 {
        let byte_index = self.byte_offsets.map_or(position, |offsets| offsets[position]);
        let bytes = self.path.as_bytes();
        let previous = if byte_index == 0 {
            CharClass::Delimiter
        } else {
            CharClass::of(bytes[byte_index - 1])
        };
        CharClass::of(bytes[byte_index]).bonus_after(previous)
    }

    fn fits_exactly(&self, query: &[T]) -> bool {
        exact_fit(self.symbols, &self.symbols[self.name_start..], query)
    }

    fn folder_start(&self) -> usize {
        self.symbols[..self.name_start.saturating_sub(1)]
            .iter()
            .rposition(|symbol| *symbol == T::SLASH)
            .map_or(0, |slash| slash + 1)
    }

    fn holds_in_order(&self, query: &[T]) -> bool {
        let mut remaining = query.iter().peekable();
        for symbol in self.symbols {
            if remaining.next_if(|wanted| *wanted == symbol).is_some() && remaining.peek().is_none() {
                return true;
            }
        }
        remaining.peek().is_none()
    }
}

/// Where a placement may start, and the earliest its last letter may land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AlignRange {
    start: usize,
    end_min: usize,
}

impl AlignRange {
    const fn from(start: usize) -> Self {
        Self { start, end_min: start }
    }
}

/// The score of one placement of a query, and where it starts within its
/// range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Alignment {
    quality: i32,
    first_position: usize,
}

/// The placement that defines a candidate's score.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placement {
    name_fit: bool,
    alignment: Alignment,
    range: AlignRange,
}

/// Which placements a candidate may still need.
///
/// Ranking turns a kind off only once a placement of that kind can no longer
/// enter the kept results, so skipping it never changes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Needed {
    folder: bool,
    crossing: bool,
}

impl Needed {
    const ALL: Self = Self {
        folder: true,
        crossing: true,
    };

    const fn to_beat(worst: MatchScore, max_crossing: i32) -> Self {
        Self {
            folder: !(worst.exact_fit || worst.name_fit),
            crossing: !(worst.exact_fit || (worst.name_fit && worst.quality > max_crossing)),
        }
    }
}

/// A running score and where its placement started; a higher score wins, and
/// an earlier start breaks a tie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reach {
    score: i32,
    start: usize,
}

impl Reach {
    const fn beats(self, other: Option<Self>) -> bool {
        match other {
            None => true,
            Some(other) => self.score > other.score || (self.score == other.score && self.start < other.start),
        }
    }
}

/// Which cell of the previous row a cell was reached from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Predecessor {
    entry: usize,
    slot: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DpCell {
    reach: Reach,
    from: Predecessor,
}

type DpSlots = [Option<DpCell>; RUN_SLOT_COUNT];

fn offer(slots: &mut DpSlots, slot: usize, reach: Reach, from: Predecessor) {
    if reach.beats(slots[slot].map(|cell| cell.reach)) {
        slots[slot] = Some(DpCell { reach, from });
    }
}

/// The bonus a letter continuing a run earns, and the run bonus after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RunStep {
    bonus: i32,
    run: i32,
}

fn consecutive_bonus(bonus: i32, run_bonus: i32) -> RunStep {
    if bonus >= BONUS_BOUNDARY && bonus > run_bonus {
        return RunStep { bonus, run: bonus };
    }
    RunStep {
        bonus: bonus.max(run_bonus.max(BONUS_CONSECUTIVE)),
        run: run_bonus,
    }
}

fn run_slot(run_bonus: i32) -> usize {
    match run_bonus.max(BONUS_CONSECUTIVE) {
        4 => 0,
        7 => 1,
        8 => 2,
        9 => 3,
        other => unreachable!("no character earns a run bonus of {other}"),
    }
}

/// One search's alignment workspace, created once and reused for every
/// candidate; nothing in it survives between calls except the positions the
/// last alignment chose.
#[derive(Debug, Default)]
struct AlignScratch {
    cells: Vec<DpSlots>,
    columns: Vec<usize>,
    row_offsets: Vec<usize>,
    forward: Vec<usize>,
    backward: Vec<usize>,
    positions: Vec<usize>,
}

fn points(count: usize) -> i32 {
    i32::try_from(count).unwrap_or(i32::MAX)
}

/// The score of one fixed placement. This is what the ranking means by a
/// placement's quality; [`align_best`] only finds the highest one quickly.
fn score_alignment<T: Symbol>(text: &AlignText<'_, T>, range_start: usize, positions: &[usize]) -> Alignment {
    let mut total = 0;
    let mut run = 0;
    for (index, &position) in positions.iter().enumerate() {
        let bonus = text.bonus_at(position);
        if index == 0 {
            total = SCORE_MATCH + bonus * BONUS_FIRST_CHAR_MULTIPLIER;
            run = bonus;
            continue;
        }
        let previous = positions[index - 1];
        if position == previous + 1 {
            let step = consecutive_bonus(bonus, run);
            total += SCORE_MATCH + step.bonus;
            run = step.run;
        } else {
            let gap = points(position - previous - 1);
            total += SCORE_MATCH + bonus + SCORE_GAP_START + (gap - 1) * SCORE_GAP_EXTENSION;
            run = bonus;
        }
    }
    Alignment {
        quality: total,
        first_position: positions[0] - range_start,
    }
}

/// Finds the best placement of `query` in the range whose last letter lands
/// at or after `range.end_min`, and leaves its positions in
/// `scratch.positions`.
///
/// Best is the highest [`score_alignment`] and, among those, the earliest
/// first position. The dynamic program is exact because its state carries the
/// run bonus the consecutive rule depends on, normalized to one of four
/// values. When the search would need more than [`MAX_ALIGN_CELLS`] cells, the
/// leftmost greedy placement is scored instead.
fn align_best<T: Symbol>(
    text: &AlignText<'_, T>,
    range: AlignRange,
    query: &[T],
    scratch: &mut AlignScratch,
) -> Option<Alignment> {
    let symbols = text.symbols;
    let length = query.len();
    if length == 0 || range.start > symbols.len() || length > symbols.len() - range.start {
        return None;
    }
    debug_assert!(range.end_min >= range.start);
    scratch.positions.clear();

    if length == 1 && symbols.len().saturating_sub(range.end_min) <= MAX_ALIGN_CELLS {
        let mut best: Option<(usize, i32)> = None;
        for (position, symbol) in symbols.iter().enumerate().skip(range.end_min) {
            if *symbol != query[0] {
                continue;
            }
            let bonus = text.bonus_at(position);
            if best.is_none_or(|(_, best_bonus)| bonus > best_bonus) {
                best = Some((position, bonus));
                if bonus == BONUS_BOUNDARY_DELIMITER {
                    break;
                }
            }
        }
        let (only, bonus) = best?;
        scratch.positions.push(only);
        return Some(Alignment {
            quality: SCORE_MATCH + bonus * BONUS_FIRST_CHAR_MULTIPLIER,
            first_position: only - range.start,
        });
    }

    scratch.forward.clear();
    for (position, symbol) in symbols.iter().enumerate().skip(range.start) {
        if scratch.forward.len() == length {
            break;
        }
        if *symbol == query[scratch.forward.len()] {
            scratch.forward.push(position);
        }
    }
    if scratch.forward.len() < length {
        return None;
    }

    scratch.backward.clear();
    scratch.backward.resize(length, 0);
    let mut back_index = length;
    for (position, symbol) in symbols.iter().enumerate().rev() {
        if back_index == 0 {
            break;
        }
        if *symbol == query[back_index - 1] {
            back_index -= 1;
            scratch.backward[back_index] = position;
        }
    }
    let last = length - 1;
    if scratch.backward[last] < range.end_min {
        return None;
    }
    if scratch.forward[last] < range.end_min {
        let mut earliest = range.end_min;
        while symbols[earliest] != query[last] {
            earliest += 1;
        }
        scratch.forward[last] = earliest;
    }

    let cells: usize = scratch
        .forward
        .iter()
        .zip(&scratch.backward)
        .map(|(first, latest)| latest - first + 1)
        .sum();
    if scratch.forward == scratch.backward || cells > MAX_ALIGN_CELLS {
        scratch.positions.extend_from_slice(&scratch.forward);
        return Some(score_alignment(text, range.start, &scratch.positions));
    }

    scratch.columns.clear();
    scratch.row_offsets.clear();
    for ((wanted, first), latest) in query.iter().zip(&scratch.forward).zip(&scratch.backward) {
        scratch.row_offsets.push(scratch.columns.len());
        for (position, symbol) in symbols.iter().enumerate().take(latest + 1).skip(*first) {
            if symbol == wanted {
                scratch.columns.push(position);
            }
        }
    }
    scratch.row_offsets.push(scratch.columns.len());
    scratch.cells.clear();
    scratch.cells.resize(scratch.columns.len(), [None; RUN_SLOT_COUNT]);

    for row in 0..length {
        let (row_begin, row_end) = (scratch.row_offsets[row], scratch.row_offsets[row + 1]);
        let (previous_begin, previous_end) = if row > 0 {
            (scratch.row_offsets[row - 1], scratch.row_offsets[row])
        } else {
            (0, 0)
        };
        let mut best_gap: Option<(Reach, Predecessor)> = None;
        let mut next_gap = previous_begin;
        let mut diagonal = previous_begin;

        for entry in row_begin..row_end {
            let position = scratch.columns[entry];
            let bonus = text.bonus_at(position);
            if row == 0 {
                scratch.cells[entry][run_slot(bonus)] = Some(DpCell {
                    reach: Reach {
                        score: SCORE_MATCH + bonus * BONUS_FIRST_CHAR_MULTIPLIER,
                        start: position,
                    },
                    from: Predecessor { entry, slot: 0 },
                });
                continue;
            }
            while next_gap < previous_end && scratch.columns[next_gap] + 2 <= position {
                let shift = points(scratch.columns[next_gap]);
                for (slot, cell) in scratch.cells[next_gap].iter().enumerate() {
                    let Some(cell) = cell else {
                        continue;
                    };
                    let shifted = Reach {
                        score: cell.reach.score + shift,
                        start: cell.reach.start,
                    };
                    if shifted.beats(best_gap.map(|(reach, _)| reach)) {
                        best_gap = Some((shifted, Predecessor { entry: next_gap, slot }));
                    }
                }
                next_gap += 1;
            }
            while diagonal < previous_end && scratch.columns[diagonal] + 1 < position {
                diagonal += 1;
            }
            let mut slots: DpSlots = [None; RUN_SLOT_COUNT];
            if diagonal < previous_end && scratch.columns[diagonal] + 1 == position {
                for (previous_slot, cell) in scratch.cells[diagonal].iter().enumerate() {
                    let Some(cell) = cell else {
                        continue;
                    };
                    let step = consecutive_bonus(bonus, RUN_SLOT_BONUS[previous_slot]);
                    offer(
                        &mut slots,
                        run_slot(step.run),
                        Reach {
                            score: cell.reach.score + SCORE_MATCH + step.bonus,
                            start: cell.reach.start,
                        },
                        Predecessor {
                            entry: diagonal,
                            slot: previous_slot,
                        },
                    );
                }
            }
            if let Some((gap, from)) = best_gap {
                offer(
                    &mut slots,
                    run_slot(bonus),
                    Reach {
                        score: gap.score - points(position) - 1 + SCORE_MATCH + bonus,
                        start: gap.start,
                    },
                    from,
                );
            }
            scratch.cells[entry] = slots;
        }
    }

    let mut best: Option<(DpCell, Predecessor)> = None;
    let row_start = scratch.row_offsets[last];
    for (offset, cells) in scratch.cells[row_start..scratch.row_offsets[length]].iter().enumerate() {
        let entry = row_start + offset;
        for (slot, cell) in cells.iter().enumerate() {
            let Some(cell) = *cell else {
                continue;
            };
            if cell.reach.beats(best.map(|(best, _)| best.reach)) {
                best = Some((cell, Predecessor { entry, slot }));
            }
        }
    }
    let (best, mut at) = best?;

    scratch.positions.resize(length, 0);
    for row in (0..length).rev() {
        scratch.positions[row] = scratch.columns[at.entry];
        if row == 0 {
            break;
        }
        at = scratch.cells[at.entry][at.slot]?.from;
    }
    debug_assert_eq!(scratch.positions[0], best.reach.start);
    Some(Alignment {
        quality: best.reach.score,
        first_position: best.reach.start - range.start,
    })
}

/// A query that spells the whole path, the name, or the name up to a dot, such
/// as `main` for `main.rs`, is an exact match.
fn exact_fit<T: Symbol>(whole: &[T], name: &[T], query: &[T]) -> bool {
    whole == query
        || name == query
        || (name.len() > query.len() && name.starts_with(query) && name[query.len()] == T::DOT)
}

/// The highest score a non-exact match can reach: the query as a run at the
/// start of the name, right after its `/`, plus [`NAME_BONUS`]. Its first
/// position is 0, because only the first letter of a name follows a `/`.
fn max_name_quality(query_len: usize) -> i32 {
    let letters = points(query_len);
    SCORE_MATCH * letters + BONUS_BOUNDARY_DELIMITER * (letters + 1) + NAME_BONUS
}

/// The highest score of a placement that starts in a parent folder and ends
/// in the name.
///
/// Without a `/` in the query such a placement skips the `/` before the name,
/// which costs at least one gap.
fn max_crossing_quality<T: Symbol>(query: &[T]) -> i32 {
    let letters = points(query.len());
    let ceiling = SCORE_MATCH * letters + BONUS_BOUNDARY_DELIMITER * (letters + 1);
    if query.contains(&T::SLASH) {
        ceiling
    } else {
        ceiling + SCORE_GAP_START
    }
}

/// Picks the placement that defines a candidate's score.
///
/// A placement ending in the file or folder name ranks above one ending in a
/// parent folder. Among those, the best placement inside the name, plus
/// [`NAME_BONUS`], competes with the best one that starts in the folder that
/// holds the name, as in `vercle` for `vercel-json/clean-urls.mdx`. Crossing
/// placements start no higher than that folder, so their search covers only
/// the folder and the name.
fn choose_placement<T: Symbol>(
    text: &AlignText<'_, T>,
    query: &[T],
    scratch: &mut AlignScratch,
    needed: Needed,
) -> Option<Placement> {
    let inside_range = AlignRange::from(text.name_start);
    let mut best = align_best(text, inside_range, query, scratch).map(|inside| Placement {
        name_fit: true,
        alignment: Alignment {
            quality: inside.quality + NAME_BONUS,
            first_position: inside.first_position,
        },
        range: inside_range,
    });
    if best.is_none() && query.len() > 1 && !text.holds_in_order(query) {
        return None;
    }
    let crossing_can_win = best.is_none_or(|inside| inside.alignment.quality < max_crossing_quality(query));
    if needed.crossing && text.name_start > 0 && query.len() > 1 && crossing_can_win {
        let range = AlignRange {
            start: text.folder_start(),
            end_min: text.name_start,
        };
        if let Some(crossing) = align_best(text, range, query, scratch)
            && best.is_none_or(|inside| crossing.quality > inside.alignment.quality)
        {
            best = Some(Placement {
                name_fit: true,
                alignment: crossing,
                range,
            });
        }
    }
    if best.is_some() || !needed.folder {
        return best;
    }
    let range = AlignRange::from(0);
    align_best(text, range, query, scratch).map(|anywhere| Placement {
        name_fit: false,
        alignment: anywhere,
        range,
    })
}

fn score_text<T: Symbol>(
    text: &AlignText<'_, T>,
    query: &[T],
    scratch: &mut AlignScratch,
    needed: Needed,
) -> Option<MatchScore> {
    if query.is_empty() || text.symbols.is_empty() {
        return None;
    }
    let exact_fit = text.fits_exactly(query);
    let needed = if exact_fit { Needed::ALL } else { needed };
    let placement = choose_placement(text, query, scratch, needed)?;
    Some(MatchScore::of(exact_fit, placement))
}

/// Scores an all-ASCII path against an all-ASCII query.
fn score_ascii(
    path: &str,
    lower: &str,
    basename_start: usize,
    query: &[u8],
    scratch: &mut AlignScratch,
    needed: Needed,
) -> Option<MatchScore> {
    let text = AlignText {
        symbols: lower.as_bytes(),
        path,
        byte_offsets: None,
        name_start: basename_start,
    };
    score_text(&text, query, scratch, needed)
}

/// A path decoded into folded characters, with the byte each one started at.
///
/// Here the buffers are reused across candidates for the same reason and there is nothing to
/// give up on, since a stored path is a `str`.
#[derive(Debug, Default)]
struct FoldedPath {
    scalars: Vec<char>,
    byte_offsets: Vec<usize>,
    basename_start: usize,
}

impl FoldedPath {
    fn decode(&mut self, path: &str, basename_byte_start: usize) {
        self.scalars.clear();
        self.byte_offsets.clear();
        self.basename_start = 0;
        for (byte_index, character) in path.char_indices() {
            if byte_index == basename_byte_start {
                self.basename_start = self.scalars.len();
            }
            self.byte_offsets.push(byte_index);
            self.scalars.push(fold(character));
        }
        if path.len() == basename_byte_start {
            self.basename_start = self.scalars.len();
        }
        self.byte_offsets.push(path.len());
    }

    fn text<'t>(&'t self, path: &'t str) -> AlignText<'t, char> {
        AlignText {
            symbols: &self.scalars,
            path,
            byte_offsets: Some(&self.byte_offsets),
            name_start: self.basename_start,
        }
    }

    fn score(&self, path: &str, query: &[char], scratch: &mut AlignScratch, needed: Needed) -> Option<MatchScore> {
        score_text(&self.text(path), query, scratch, needed)
    }

    fn matched_spans(&self, path: &str, query: &[char], scratch: &mut AlignScratch) -> Vec<MatchSpan> {
        let text = self.text(path);
        let Some(placement) = choose_placement(&text, query, scratch, Needed::ALL) else {
            return Vec::new();
        };
        if align_best(&text, placement.range, query, scratch).is_none() {
            return Vec::new();
        }
        let offsets: Vec<usize> = scratch
            .positions
            .iter()
            .map(|position| self.byte_offsets[*position])
            .collect();
        spans_over_clusters(path, &offsets)
    }
}

/// Turns matched byte offsets into the stretches a renderer can underline.
///
/// A match on any character of a display cluster underlines the whole cluster,
/// and two clusters that touch are one stretch, because the alternative is an
/// underline that stops in the middle of what looks like a single character.
fn spans_over_clusters(path: &str, matched_offsets: &[usize]) -> Vec<MatchSpan> {
    let mut spans: Vec<MatchSpan> = Vec::new();
    let mut matched = matched_offsets.iter().peekable();
    let mut cursor = 0;
    while cursor < path.len() && matched.peek().is_some() {
        let cluster_start = cursor;
        let first = display_unit_at(path, cursor);
        if first.byte_len() == 0 {
            break;
        }
        cursor += first.byte_len();
        while cursor < path.len() {
            let continuation = display_unit_at(path, cursor);
            if continuation.byte_len() == 0 || continuation.cell_width() != 0 {
                break;
            }
            cursor += continuation.byte_len();
        }

        let mut cluster_matched = false;
        while matched.next_if(|offset| **offset < cursor).is_some() {
            cluster_matched = true;
        }
        if !cluster_matched {
            continue;
        }
        match spans.last_mut() {
            Some(last) if last.byte_end == cluster_start => last.byte_end = cursor,
            _ => spans.push(MatchSpan {
                byte_start: cluster_start,
                byte_end: cursor,
            }),
        }
    }
    spans
}

#[cfg(test)]
mod tests;
