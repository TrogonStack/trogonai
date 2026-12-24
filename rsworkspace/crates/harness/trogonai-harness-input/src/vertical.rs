//! Moving the cursor up and down without losing the column it started in.
//!
//! Nothing here measures text. Where the cursor would land and how far across
//! the line that is are both worked out by whatever laid the text out and passed
//! in, which is what keeps a file about intent out of the business of fonts,
//! wrapping and terminal width.

use trogonai_harness_text::Composer;

use crate::entities::RegisteredEntities;

/// How far across the line the cursor is trying to stay.
///
/// Counted in display cells from the start of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct PreferredColumn(usize);

impl PreferredColumn {
    /// The column `cells` across from the start of the line.
    #[must_use]
    pub const fn new(cells: usize) -> Self {
        Self(cells)
    }

    /// How many cells across the line it is.
    #[must_use]
    pub const fn cells(self) -> usize {
        self.0
    }
}

/// What a proposed target means for the cursor.
enum Decision {
    /// Forget the column being aimed at, and leave the cursor alone.
    Reset,
    /// Move there, and aim at this column from now on.
    Move {
        at: usize,
        preferred_column: PreferredColumn,
    },
}

/// What to do about a target the layout proposed.
///
/// A target of [`None`] is the layout saying there is no line that way. A target
/// inside a registered entity is a position inside something that stands for
/// other text, which is not a place a cursor can be.
fn decide_target(
    text: &str,
    entities: &RegisteredEntities,
    target: Option<usize>,
    preferred_column: PreferredColumn,
) -> Decision {
    let Some(at) = target else {
        return Decision::Reset;
    };
    if entities.entity_containing(text, at).is_some() {
        return Decision::Reset;
    }
    Decision::Move { at, preferred_column }
}

/// The column a run of up and down presses is aiming at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VerticalNavigation {
    preferred_column: Option<PreferredColumn>,
}

impl VerticalNavigation {
    /// A cursor that is not aiming at any column yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { preferred_column: None }
    }

    /// The column being aimed at, if a move established one.
    #[must_use]
    pub const fn preferred_column(self) -> Option<PreferredColumn> {
        self.preferred_column
    }

    /// Stops aiming at any column.
    pub const fn reset(&mut self) {
        self.preferred_column = None;
    }

    /// Moves the cursor to `target`, and answers whether it went.
    pub fn apply_target(
        &mut self,
        composer: &mut Composer,
        entities: &RegisteredEntities,
        target: Option<usize>,
        preferred_column: PreferredColumn,
    ) -> bool {
        self.apply_target_with_selection(composer, entities, target, preferred_column, false)
    }

    /// Moves the cursor to `target`, selecting on the way when asked to.
    ///
    /// A refused target leaves the composer exactly as it was, selection
    /// included: the person pressed a key that turned out to have nowhere to go,
    /// and losing their selection over it would be a second surprise.
    pub fn apply_target_with_selection(
        &mut self,
        composer: &mut Composer,
        entities: &RegisteredEntities,
        target: Option<usize>,
        preferred_column: PreferredColumn,
        extend_selection: bool,
    ) -> bool {
        match decide_target(composer.text(), entities, target, preferred_column) {
            Decision::Reset => {
                self.reset();
                false
            }
            Decision::Move { at, preferred_column } => {
                composer.move_cursor_to(at, extend_selection);
                self.preferred_column = Some(preferred_column);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests;
