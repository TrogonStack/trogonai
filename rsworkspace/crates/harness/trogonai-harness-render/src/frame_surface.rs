//! Owned terminal cells assembled under a frame paint plan.

use thiserror::Error;
use trogonai_harness_terminal::engine::{Cell, FeedError, FeedStats, Grid, HyperlinkResource, InvalidGridSize, Style};

use crate::frame_types::FrameRect;
use crate::paint_plan::{CellOwner, PaintPlan};

/// One cell and the frame component that owns it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameCell {
    /// Unicode codepoint.
    pub codepoint: char,
    /// Display width.
    pub width: u8,
    /// Identifier in this surface's combining-suffix pool.
    pub combining_suffix_id: u32,
    /// Terminal presentation.
    pub style: Style,
    /// Frame component owning this cell.
    pub owner: CellOwner,
}

/// Permitted relationship between an existing and replacement owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OwnerWritePolicy {
    /// Only the same owner may replace a cell.
    SameOwner,
    /// Activity may replace transcript cells on the planned overlay row.
    ActivityOverTranscript,
    /// Diagnostic clearing may replace any non-shell cell.
    DiagnosticOverwrite,
}

/// A frame-surface operation failed.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum FrameSurfaceError {
    /// Allocation or bounded parser capacity was exhausted.
    #[error("out of memory")]
    OutOfMemory,
    /// Grid dimensions or cell count disagree.
    #[error("invalid grid size")]
    InvalidGridSize,
    /// ANSI content exceeded its assigned band.
    #[error("ANSI content exceeded its frame band")]
    AnsiBandOverflow,
    /// A cell coordinate is outside the surface.
    #[error("cell coordinate is out of bounds")]
    OutOfBounds,
    /// A write tried to change owners without an applicable policy.
    #[error("frame cell owner conflict")]
    OwnerConflict,
    /// A write tried to mutate shell-owned content.
    #[error("preserved shell content cannot be mutated")]
    PreservedShellMutation,
    /// A write targeted rows not assigned to its owner.
    #[error("write is outside the owner's frame band")]
    WriteOutsideBand,
    /// A cell has no legal owner at its row.
    #[error("frame-owned cell is outside its planned band")]
    UnownedTrogonaiCell,
    /// The target cursor is outside the surface.
    #[error("cursor target is out of bounds")]
    CursorOutOfBounds,
    /// A wide-cell lead or continuation is malformed.
    #[error("wide-cell invariant is violated")]
    WideCellInvariantViolation,
    /// A cell names a hyperlink absent from its source grid.
    #[error("cell names a missing hyperlink")]
    MissingHyperlinkResource,
    /// A cell names a combining suffix absent from its source grid.
    #[error("cell names a missing combining suffix")]
    MissingCombiningSuffixResource,
}

impl From<InvalidGridSize> for FrameSurfaceError {
    fn from(_: InvalidGridSize) -> Self {
        Self::InvalidGridSize
    }
}

/// Rows touched by an ANSI band write.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AnsiBandWriteResult {
    /// Number of rows touched.
    pub rows_touched: u16,
    /// First touched destination row.
    pub first_row: u16,
    /// Last touched destination row.
    pub last_row: u16,
}

#[derive(Clone, Copy)]
struct AnsiBandWritePlan {
    start_row: u16,
    max_rows: u16,
    owner: CellOwner,
    policy: OwnerWritePolicy,
    autowrap: bool,
}

impl AnsiBandWritePlan {
    fn resolve(
        surface: &FrameSurface,
        start_row: u16,
        max_rows: u16,
        owner: CellOwner,
        policy: OwnerWritePolicy,
        autowrap: bool,
    ) -> Result<Self, FrameSurfaceError> {
        if start_row == 0 || max_rows == 0 {
            return Err(FrameSurfaceError::WriteOutsideBand);
        }
        let end_row = start_row.saturating_add(max_rows).saturating_sub(1);
        if end_row > surface.rows {
            return Err(FrameSurfaceError::WriteOutsideBand);
        }
        if !(start_row..=end_row).all(|row| surface.owner_planned_for_row(row, owner, policy)) {
            return Err(FrameSurfaceError::WriteOutsideBand);
        }
        Ok(Self {
            start_row,
            max_rows,
            owner,
            policy,
            autowrap,
        })
    }

    const fn destination_row(self, source_row: u16) -> u16 {
        self.start_row + source_row - 1
    }

    fn overflowed(self, grid: &Grid, stats: &FeedStats) -> bool {
        stats.scrolled || stats.max_row_touched > self.max_rows || grid.cursor_row() > self.max_rows
    }

    fn result(self, stats: &FeedStats) -> AnsiBandWriteResult {
        if stats.max_row_touched == 0 {
            return AnsiBandWriteResult::default();
        }
        AnsiBandWriteResult {
            rows_touched: stats.max_row_touched,
            first_row: self.start_row,
            last_row: self.start_row + stats.max_row_touched - 1,
        }
    }
}

/// Mutable frame buffer enforcing paint-plan ownership.
#[derive(Clone, Debug)]
pub struct FrameSurface {
    rows: u16,
    cols: u16,
    cells: Vec<FrameCell>,
    hyperlinks: Vec<HyperlinkResource>,
    combining_suffixes: Vec<String>,
    /// Paint plan governing this surface.
    pub plan: PaintPlan,
    cursor_target: Option<crate::paint_plan::FrameCursorTarget>,
}

impl FrameSurface {
    /// Creates a frame surface, retaining only shell-owned cells from `previous`.
    pub fn from_shadow(plan: PaintPlan, previous: &Grid) -> Result<Self, FrameSurfaceError> {
        if plan.layout.rows() == 0
            || plan.layout.cols() == 0
            || previous.rows() != plan.layout.rows()
            || previous.cols() != plan.layout.cols()
        {
            return Err(FrameSurfaceError::InvalidGridSize);
        }
        let mut hyperlinks = Vec::new();
        let mut id = 1;
        while let Some(link) = previous.hyperlink(id) {
            hyperlinks.push(link.clone());
            id += 1;
        }
        let mut combining_suffixes = Vec::new();
        let mut id = 1;
        while let Some(suffix) = previous.combining_suffix(id) {
            combining_suffixes.push(suffix.to_owned());
            id += 1;
        }
        let rows = plan.layout.rows();
        let cols = plan.layout.cols();
        let mut surface = Self {
            rows,
            cols,
            cells: Vec::with_capacity(usize::from(rows) * usize::from(cols)),
            hyperlinks,
            combining_suffixes,
            plan,
            cursor_target: plan.cursor_target,
        };
        for row in 1..=rows {
            let owner = surface.initial_owner_for_row(row);
            for col in 1..=cols {
                let cell = if owner == CellOwner::PreservedShell {
                    surface.frame_cell_from_authoritative_grid(
                        previous,
                        previous.cell_at(row, col).ok_or(FrameSurfaceError::InvalidGridSize)?,
                        owner,
                    )?
                } else {
                    blank_cell(owner)
                };
                surface.cells.push(cell);
            }
        }
        Ok(surface)
    }

    /// Retains authoritative transcript cells from a source grid.
    pub fn retain_transcript_band_from_grid(
        &mut self,
        source: &Grid,
        source_area: FrameRect,
    ) -> Result<(), FrameSurfaceError> {
        if source.rows() != self.rows || source.cols() != self.cols {
            return Err(FrameSurfaceError::InvalidGridSize);
        }
        if source_area.is_empty() {
            return Ok(());
        }
        if !self.plan.transcript_band.contains_row(source_area.top)
            || !self.plan.transcript_band.contains_row(source_area.bottom)
        {
            return Err(FrameSurfaceError::WriteOutsideBand);
        }
        for row in source_area.top..=source_area.bottom {
            for col in 1..=self.cols {
                let index = self.index(row, col).ok_or(FrameSurfaceError::OutOfBounds)?;
                let source_cell = source.cell_at(row, col).ok_or(FrameSurfaceError::InvalidGridSize)?;
                self.cells[index] =
                    self.frame_cell_from_authoritative_grid(source, source_cell, CellOwner::Transcript)?;
            }
        }
        Ok(())
    }

    /// Returns a copy of one surface cell.
    #[must_use]
    pub fn cell_at(&self, row: u16, col: u16) -> Option<FrameCell> {
        self.index(row, col).map(|index| self.cells[index])
    }

    /// Returns the hyperlink for a surface-local id.
    #[must_use]
    pub fn hyperlink(&self, id: u32) -> Option<&HyperlinkResource> {
        usize::try_from(id.checked_sub(1)?)
            .ok()
            .and_then(|index| self.hyperlinks.get(index))
    }

    /// Returns the hyperlink URL for a surface-local id.
    #[must_use]
    pub fn hyperlink_url(&self, id: u32) -> Option<&[u8]> {
        self.hyperlink(id).map(HyperlinkResource::uri)
    }

    /// Returns the OSC 8 parameters for a surface-local id.
    #[must_use]
    pub fn hyperlink_params(&self, id: u32) -> Option<&[u8]> {
        self.hyperlink(id).map(HyperlinkResource::params)
    }

    /// Returns the cursor target currently attached to the frame.
    #[must_use]
    pub const fn cursor_target(&self) -> Option<crate::paint_plan::FrameCursorTarget> {
        self.cursor_target
    }

    /// Replaces the cursor target attached to the frame.
    pub const fn set_cursor_target(&mut self, cursor_target: crate::paint_plan::FrameCursorTarget) {
        self.cursor_target = Some(cursor_target);
    }

    /// Returns the combining suffix for a surface-local id.
    #[must_use]
    pub fn combining_suffix(&self, id: u32) -> Option<&str> {
        usize::try_from(id.checked_sub(1)?)
            .ok()
            .and_then(|index| self.combining_suffixes.get(index))
            .map(String::as_str)
    }

    /// Interns a hyperlink and returns its surface-local id. Links on the same
    /// URI with different OSC 8 parameters keep separate ids.
    pub fn intern_hyperlink(&mut self, link: &HyperlinkResource) -> u32 {
        if let Some(index) = self.hyperlinks.iter().position(|known| known == link) {
            return u32::try_from(index + 1).unwrap_or(u32::MAX);
        }
        self.hyperlinks.push(link.clone());
        u32::try_from(self.hyperlinks.len()).unwrap_or(u32::MAX)
    }

    fn intern_combining_suffix(&mut self, suffix: &str) -> u32 {
        if let Some(index) = self.combining_suffixes.iter().position(|known| known == suffix) {
            return u32::try_from(index + 1).unwrap_or(u32::MAX);
        }
        self.combining_suffixes.push(suffix.to_owned());
        u32::try_from(self.combining_suffixes.len()).unwrap_or(u32::MAX)
    }

    /// Replaces one cell after enforcing geometry and ownership.
    pub fn write_cell(
        &mut self,
        row: u16,
        col: u16,
        cell: FrameCell,
        policy: OwnerWritePolicy,
    ) -> Result<(), FrameSurfaceError> {
        let index = self.index(row, col).ok_or(FrameSurfaceError::OutOfBounds)?;
        if cell.width > 2 || (cell.width == 2 && col == self.cols) || (cell.width == 0 && cell.combining_suffix_id != 0)
        {
            return Err(FrameSurfaceError::WideCellInvariantViolation);
        }
        self.validate_write(row, self.cells[index].owner, cell.owner, policy)?;
        self.cells[index] = cell;
        Ok(())
    }

    /// Feeds ANSI with automatic wrapping and copies the result into a band.
    pub fn write_ansi_band(
        &mut self,
        start_row: u16,
        max_rows: u16,
        bytes: &[u8],
        owner: CellOwner,
        policy: OwnerWritePolicy,
    ) -> Result<AnsiBandWriteResult, FrameSurfaceError> {
        self.write_ansi_band_with_autowrap(start_row, max_rows, bytes, owner, policy, true)
    }

    /// Feeds ANSI with automatic wrapping disabled.
    pub fn write_ansi_band_no_wrap(
        &mut self,
        start_row: u16,
        max_rows: u16,
        bytes: &[u8],
        owner: CellOwner,
        policy: OwnerWritePolicy,
    ) -> Result<AnsiBandWriteResult, FrameSurfaceError> {
        self.write_ansi_band_with_autowrap(start_row, max_rows, bytes, owner, policy, false)
    }

    fn write_ansi_band_with_autowrap(
        &mut self,
        start_row: u16,
        max_rows: u16,
        bytes: &[u8],
        owner: CellOwner,
        policy: OwnerWritePolicy,
        autowrap: bool,
    ) -> Result<AnsiBandWriteResult, FrameSurfaceError> {
        let plan = AnsiBandWritePlan::resolve(self, start_row, max_rows, owner, policy, autowrap)?;
        let (grid, stats) = self.feed_ansi_band(plan, bytes)?;
        for source_row in 1..=plan.max_rows {
            let destination_row = plan.destination_row(source_row);
            for col in 1..=self.cols {
                let source_cell = grid
                    .cell_at(source_row, col)
                    .ok_or(FrameSurfaceError::InvalidGridSize)?;
                let frame_cell = self.frame_cell_from_grid(&grid, source_cell, plan.owner)?;
                self.write_cell(destination_row, col, frame_cell, plan.policy)?;
            }
        }
        Ok(plan.result(&stats))
    }

    fn feed_ansi_band(&self, plan: AnsiBandWritePlan, bytes: &[u8]) -> Result<(Grid, FeedStats), FrameSurfaceError> {
        let mut grid = Grid::new(self.cols, plan.max_rows.saturating_add(1))?;
        grid.set_autowrap(plan.autowrap);
        let mut stats = FeedStats::default();
        grid.feed_with_stats(bytes, &mut stats).map_err(map_feed_error)?;
        if plan.overflowed(&grid, &stats) {
            return Err(FrameSurfaceError::AnsiBandOverflow);
        }
        Ok((grid, stats))
    }

    /// Materializes this surface as a terminal grid.
    pub fn copy_to_target_grid(&self) -> Result<Grid, FrameSurfaceError> {
        let cells = self
            .cells
            .iter()
            .map(|cell| Cell {
                codepoint: cell.codepoint,
                width: cell.width,
                combining_suffix_id: cell.combining_suffix_id,
                style: cell.style,
            })
            .collect();
        let cursor = self
            .cursor_target
            .map(|cursor| (cursor.row, cursor.col, cursor.visible));
        Ok(Grid::from_frame(
            self.cols,
            self.rows,
            cells,
            self.hyperlinks.clone(),
            self.combining_suffixes.clone(),
            cursor,
        )?)
    }

    /// Removes foreground/background colors while preserving emphasis, links and shell cells.
    pub fn remove_trogonai_owned_colors(&mut self) {
        for cell in &mut self.cells {
            if cell.owner != CellOwner::PreservedShell {
                cell.style.fg = trogonai_harness_terminal::engine::Color::Default;
                cell.style.bg = trogonai_harness_terminal::engine::Color::Default;
            }
        }
    }

    /// Removes presentation from trogonai-owned cells while preserving geometry.
    pub fn neutralize_trogonai_owned_presentation(&mut self) {
        for cell in &mut self.cells {
            if cell.owner != CellOwner::PreservedShell {
                cell.style = Style::default();
            }
        }
    }

    /// Validates cell count, cursor, ownership, resources, and wide cells.
    pub fn validate(&self) -> Result<(), FrameSurfaceError> {
        if self.cells.len() != usize::from(self.rows) * usize::from(self.cols) {
            return Err(FrameSurfaceError::InvalidGridSize);
        }
        if let Some(cursor) = self.cursor_target
            && (cursor.row == 0 || cursor.row > self.rows || cursor.col == 0 || cursor.col > self.cols)
        {
            return Err(FrameSurfaceError::CursorOutOfBounds);
        }
        for row in 1..=self.rows {
            for col in 1..=self.cols {
                let cell = self.cell_at(row, col).ok_or(FrameSurfaceError::OutOfBounds)?;
                if !self.owner_legal_at(row, cell.owner) {
                    return Err(FrameSurfaceError::UnownedTrogonaiCell);
                }
                if cell.style.hyperlink_id != 0 && self.hyperlink_url(cell.style.hyperlink_id).is_none() {
                    return Err(FrameSurfaceError::MissingHyperlinkResource);
                }
                if cell.combining_suffix_id != 0 && self.combining_suffix(cell.combining_suffix_id).is_none() {
                    return Err(FrameSurfaceError::MissingCombiningSuffixResource);
                }
                self.validate_wide_cell(row, col, cell)?;
            }
        }
        Ok(())
    }

    fn initial_owner_for_row(&self, row: u16) -> CellOwner {
        if self.plan.preserved_band.contains_row(row) {
            CellOwner::PreservedShell
        } else if self.plan.blank_band.contains_row(row) {
            CellOwner::Gap
        } else if self.plan.activity_band.contains_row(row) {
            CellOwner::Activity
        } else if self.plan.footer_gap_band.contains_row(row) {
            CellOwner::Gap
        } else if self.plan.footer_band.contains_row(row) {
            CellOwner::Footer
        } else if self.plan.transcript_band.contains_row(row) {
            CellOwner::Transcript
        } else if self.invalidation_contains(row) {
            CellOwner::DiagnosticClear
        } else {
            CellOwner::PreservedShell
        }
    }

    fn frame_cell_from_grid(
        &mut self,
        grid: &Grid,
        cell: Cell,
        owner: CellOwner,
    ) -> Result<FrameCell, FrameSurfaceError> {
        let combining_suffix_id = if cell.combining_suffix_id == 0 {
            0
        } else {
            let suffix = grid
                .combining_suffix(cell.combining_suffix_id)
                .ok_or(FrameSurfaceError::MissingCombiningSuffixResource)?;
            self.intern_combining_suffix(suffix)
        };
        let mut style = cell.style;
        if style.hyperlink_id != 0 {
            let link = grid
                .hyperlink(style.hyperlink_id)
                .ok_or(FrameSurfaceError::MissingHyperlinkResource)?
                .clone();
            style.hyperlink_id = self.intern_hyperlink(&link);
        }
        Ok(FrameCell {
            codepoint: cell.codepoint,
            width: cell.width,
            combining_suffix_id,
            style,
            owner,
        })
    }

    fn frame_cell_from_authoritative_grid(
        &self,
        grid: &Grid,
        cell: Cell,
        owner: CellOwner,
    ) -> Result<FrameCell, FrameSurfaceError> {
        if cell.style.hyperlink_id != 0 {
            let source = grid
                .hyperlink(cell.style.hyperlink_id)
                .ok_or(FrameSurfaceError::MissingHyperlinkResource)?;
            let imported = self
                .hyperlink(cell.style.hyperlink_id)
                .ok_or(FrameSurfaceError::MissingHyperlinkResource)?;
            if source != imported {
                return Err(FrameSurfaceError::MissingHyperlinkResource);
            }
        }
        if cell.combining_suffix_id != 0 {
            let source = grid
                .combining_suffix(cell.combining_suffix_id)
                .ok_or(FrameSurfaceError::MissingCombiningSuffixResource)?;
            let imported = self
                .combining_suffix(cell.combining_suffix_id)
                .ok_or(FrameSurfaceError::MissingCombiningSuffixResource)?;
            if source != imported {
                return Err(FrameSurfaceError::MissingCombiningSuffixResource);
            }
        }
        Ok(FrameCell {
            codepoint: cell.codepoint,
            width: cell.width,
            combining_suffix_id: cell.combining_suffix_id,
            style: cell.style,
            owner,
        })
    }

    fn validate_write(
        &self,
        row: u16,
        current_owner: CellOwner,
        next_owner: CellOwner,
        policy: OwnerWritePolicy,
    ) -> Result<(), FrameSurfaceError> {
        if current_owner == CellOwner::PreservedShell {
            return Err(FrameSurfaceError::PreservedShellMutation);
        }
        if !self.owner_planned_for_row(row, next_owner, policy) {
            return Err(FrameSurfaceError::WriteOutsideBand);
        }
        if current_owner == next_owner
            || (policy == OwnerWritePolicy::ActivityOverTranscript
                && next_owner == CellOwner::Activity
                && current_owner == CellOwner::Transcript
                && self.activity_overlay_row() == row)
            || (policy == OwnerWritePolicy::DiagnosticOverwrite && next_owner == CellOwner::DiagnosticClear)
        {
            return Ok(());
        }
        Err(FrameSurfaceError::OwnerConflict)
    }

    fn owner_planned_for_row(&self, row: u16, owner: CellOwner, policy: OwnerWritePolicy) -> bool {
        match owner {
            CellOwner::PreservedShell => self.plan.preserved_band.contains_row(row),
            CellOwner::Transcript => self.plan.transcript_band.contains_row(row),
            CellOwner::Gap => self.plan.blank_band.contains_row(row) || self.plan.footer_gap_band.contains_row(row),
            CellOwner::Activity => {
                self.plan.activity_band.contains_row(row)
                    || (policy == OwnerWritePolicy::ActivityOverTranscript && self.activity_overlay_row() == row)
            }
            CellOwner::Footer => self.plan.footer_band.contains_row(row),
            CellOwner::DiagnosticClear => {
                self.invalidation_contains(row) || policy == OwnerWritePolicy::DiagnosticOverwrite
            }
        }
    }

    fn owner_legal_at(&self, row: u16, owner: CellOwner) -> bool {
        match owner {
            CellOwner::PreservedShell => {
                self.plan.preserved_band.contains_row(row) || !self.any_owned_band_contains(row)
            }
            CellOwner::Transcript => self.plan.transcript_band.contains_row(row),
            CellOwner::Gap => self.plan.blank_band.contains_row(row) || self.plan.footer_gap_band.contains_row(row),
            CellOwner::Activity => self.plan.activity_band.contains_row(row) || self.activity_overlay_row() == row,
            CellOwner::Footer => self.plan.footer_band.contains_row(row),
            CellOwner::DiagnosticClear => self.invalidation_contains(row),
        }
    }

    fn any_owned_band_contains(&self, row: u16) -> bool {
        self.plan.transcript_band.contains_row(row)
            || self.plan.blank_band.contains_row(row)
            || self.plan.activity_band.contains_row(row)
            || self.plan.footer_gap_band.contains_row(row)
            || self.plan.footer_band.contains_row(row)
            || self.invalidation_contains(row)
    }

    fn activity_overlay_row(&self) -> u16 {
        match self.plan.activity {
            crate::activity_overlay::ActivityPlacement::OverlayEntry(row) => row,
            crate::activity_overlay::ActivityPlacement::None
            | crate::activity_overlay::ActivityPlacement::TransientRow { .. } => 0,
        }
    }

    fn invalidation_contains(&self, row: u16) -> bool {
        self.plan
            .invalidation
            .ranges()
            .iter()
            .any(|range| row >= range.top && row <= range.bottom)
    }

    fn validate_wide_cell(&self, row: u16, col: u16, cell: FrameCell) -> Result<(), FrameSurfaceError> {
        let valid = match cell.width {
            0 => {
                col > 1
                    && self.cell_at(row, col - 1).is_some_and(|previous| {
                        previous.width == 2
                            && cell.codepoint == '\0'
                            && cell.combining_suffix_id == 0
                            && cell.style == previous.style
                    })
            }
            1 => true,
            2 => {
                col < self.cols
                    && self.cell_at(row, col + 1).is_some_and(|next| {
                        next.width == 0
                            && next.codepoint == '\0'
                            && next.combining_suffix_id == 0
                            && next.style == cell.style
                    })
            }
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(FrameSurfaceError::WideCellInvariantViolation)
        }
    }

    fn index(&self, row: u16, col: u16) -> Option<usize> {
        if row == 0 || row > self.rows || col == 0 || col > self.cols {
            None
        } else {
            Some((usize::from(row) - 1) * usize::from(self.cols) + usize::from(col) - 1)
        }
    }
}

fn blank_cell(owner: CellOwner) -> FrameCell {
    FrameCell {
        codepoint: ' ',
        width: 1,
        combining_suffix_id: 0,
        style: Style::default(),
        owner,
    }
}

fn map_feed_error(error: FeedError) -> FrameSurfaceError {
    let _ = error;
    FrameSurfaceError::OutOfMemory
}

#[cfg(test)]
mod tests;
