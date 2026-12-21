/// How many paths one index will hold.
pub const MAX_INDEXED_FILES: usize = 100_000;

/// How long a path may be to be worth indexing, in bytes.
pub const MAX_PATH_LEN: usize = 2048;

/// The length of a SHA-256 digest in bytes.
pub const SHA256_DIGEST_LEN: usize = 32;

/// How many ranked results one search will produce.
pub const MAX_SEARCH_RESULTS: usize = 64;

pub(super) const MAX_ALIGN_CELLS: usize = 4096;

pub(super) const RUN_SLOT_COUNT: usize = 4;

pub(super) const RUN_SLOT_BONUS: [i32; RUN_SLOT_COUNT] = [4, 7, 8, 9];

pub(super) const SCORE_MATCH: i32 = 16;

pub(super) const SCORE_GAP_START: i32 = -3;

pub(super) const SCORE_GAP_EXTENSION: i32 = -1;

pub(super) const BONUS_BOUNDARY: i32 = SCORE_MATCH / 2;

pub(super) const BONUS_NON_WORD: i32 = SCORE_MATCH / 2;

pub(super) const BONUS_CAMEL_123: i32 = BONUS_BOUNDARY + SCORE_GAP_EXTENSION;

pub(super) const BONUS_CONSECUTIVE: i32 = -(SCORE_GAP_START + SCORE_GAP_EXTENSION);

pub(super) const BONUS_FIRST_CHAR_MULTIPLIER: i32 = 2;

pub(super) const BONUS_BOUNDARY_WHITE: i32 = BONUS_BOUNDARY;

pub(super) const BONUS_BOUNDARY_DELIMITER: i32 = BONUS_BOUNDARY + 1;

/// Points a placement inside the file or folder name earns over one that
/// starts in the folder holding the name.
///
/// A close call favors the name, so for `abcd`, `src/x/ab-cd.ts` stays above
/// `src/ab/cd.ts`, while a clean folder-plus-name match such as `vercle` for
/// `vercel-json/clean-urls.mdx` can still beat letters scattered through a
/// name.
pub(super) const NAME_BONUS: i32 = 4;

const _: () = {
    let bonuses = [
        BONUS_BOUNDARY,
        BONUS_NON_WORD,
        BONUS_CAMEL_123,
        BONUS_CONSECUTIVE,
        BONUS_BOUNDARY_WHITE,
    ];
    let mut index = 0;
    while index < bonuses.len() {
        assert!(bonuses[index] <= BONUS_BOUNDARY_DELIMITER);
        index += 1;
    }
};
