//! Handing back one page of a child's messages, events or tool activity.

use std::fmt;

use crate::limits::{DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT};
use crate::validation::ValidationError;

/// How many items of a page somebody asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageLimit(usize);

impl PageLimit {
    /// How many items a page holds when nobody says.
    pub const DEFAULT: Self = Self(DEFAULT_PAGE_LIMIT);

    /// A page of one item.
    pub const ONE: Self = Self(1);

    /// The largest page anyone may ask for.
    pub const MAX: Self = Self(MAX_PAGE_LIMIT);

    /// The page size, if a page could be that size.
    ///
    /// # Errors
    ///
    /// [`ValidationError::InvalidPageLimit`] for zero, or for more than
    /// [`MAX_PAGE_LIMIT`].
    pub const fn new(requested: usize) -> Result<Self, ValidationError> {
        if requested == 0 || requested > MAX_PAGE_LIMIT {
            Err(ValidationError::InvalidPageLimit)
        } else {
            Ok(Self(requested))
        }
    }

    /// The page size as a number.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

impl Default for PageLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Where the next page starts, and which run of items it starts within.
///
/// The generation is what makes a cursor safe to hand back out: the items a
/// cursor points into can be replaced wholesale, and an offset alone would then
/// point at whatever happened to land there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cursor {
    /// Which run of items this offset counts within.
    pub generation: u64,
    /// How far into that run the next page starts.
    pub offset: usize,
}

impl Cursor {
    /// The cursor this text names.
    ///
    /// # Errors
    ///
    /// [`ValidationError::InvalidCursor`] for anything this crate did not
    /// write, which callers report as a cursor that came from somewhere else.
    pub fn parse(text: &str) -> Result<Self, ValidationError> {
        let mut parts = text.split(':');
        let (Some("v1"), Some(generation), Some(offset), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(ValidationError::InvalidCursor);
        };
        Ok(Self {
            generation: generation.parse().map_err(|_| ValidationError::InvalidCursor)?,
            offset: offset.parse().map_err(|_| ValidationError::InvalidCursor)?,
        })
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "v1:{}:{}", self.generation, self.offset)
    }
}

/// Which items a page covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageWindow {
    /// The first item on the page.
    pub start: usize,
    /// One past the last item on the page.
    pub end: usize,
    /// Whether asking again would bring back more.
    pub has_more: bool,
}

/// What came of asking for a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageDecision {
    /// The items to hand back.
    Page(PageWindow),
    /// The cursor pointed into a run of items that no longer exists.
    StaleCursor,
}

/// Which items to hand back for one request.
#[must_use]
pub fn decide_page(total: usize, generation: u64, cursor: Option<Cursor>, limit: PageLimit) -> PageDecision {
    let start = match cursor {
        Some(cursor) => {
            if cursor.generation != generation || cursor.offset > total {
                return PageDecision::StaleCursor;
            }
            cursor.offset
        }
        None => 0,
    };
    let end = start.checked_add(limit.get()).unwrap_or(total);
    PageDecision::Page(PageWindow {
        start,
        end: end.min(total),
        has_more: end < total,
    })
}

#[cfg(test)]
mod tests;
