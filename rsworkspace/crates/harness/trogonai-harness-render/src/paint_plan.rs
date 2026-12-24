//! Frame ownership, invalidation, and repaint planning.

use thiserror::Error;
use trogonai_harness_types::Layout;

use crate::activity_overlay::ActivityPlacement;
use crate::footer_layout::FooterRows;
use crate::viewport_selection::ViewportSelection;

/// The frame component that owns a terminal cell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellOwner {
    /// Shell content preserved above the rendered frame.
    PreservedShell,
    /// Transcript content.
    Transcript,
    /// A blank gap owned by the frame.
    Gap,
    /// Transient activity content.
    Activity,
    /// Footer content.
    Footer,
    /// Cells cleared for diagnostics.
    DiagnosticClear,
}

/// An inclusive, one-based terminal row band.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameBand {
    /// First row in the band.
    pub top: u16,
    /// Last row in the band.
    pub bottom: u16,
    /// Component that owns the band.
    pub owner: CellOwner,
}

impl FrameBand {
    /// Builds an empty band with the supplied owner.
    #[must_use]
    pub const fn empty(owner: CellOwner) -> Self {
        Self {
            top: 0,
            bottom: 0,
            owner,
        }
    }

    /// Returns whether the band is empty.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.top == 0 && self.bottom == 0
    }

    /// Returns whether the band contains a one-based row.
    #[must_use]
    pub const fn contains_row(self, row: u16) -> bool {
        !self.is_empty() && row >= self.top && row <= self.bottom
    }
}

/// Maps activity placement to the rows it owns.
#[must_use]
pub const fn activity_band(activity: ActivityPlacement) -> FrameBand {
    match activity {
        ActivityPlacement::TransientRow {
            row,
            row_count,
            tool_row,
            ..
        } => FrameBand {
            top: match tool_row {
                Some(tool_row) => tool_row,
                None => row,
            },
            bottom: row.saturating_add(row_count).saturating_sub(1),
            owner: CellOwner::Activity,
        },
        ActivityPlacement::None | ActivityPlacement::OverlayEntry(_) => FrameBand::empty(CellOwner::Activity),
    }
}

/// Returns the inclusive span of all painted content bands.
#[must_use]
pub fn painted_content_band(plan: PaintPlan) -> FrameBand {
    let mut top = 0;
    let mut bottom = 0;
    include_band(&mut top, &mut bottom, plan.transcript_band);
    include_band(&mut top, &mut bottom, plan.activity_band);
    include_band(&mut top, &mut bottom, plan.footer_band);
    if top == 0 {
        return FrameBand::empty(CellOwner::Transcript);
    }
    FrameBand {
        top,
        bottom,
        owner: CellOwner::Transcript,
    }
}

/// Returns the rows affected when the painted content band changes.
#[must_use]
pub fn painted_band_change(plan: PaintPlan, previous: FrameBand) -> Option<FrameBand> {
    let current = painted_content_band(plan);
    let clamped_previous = clamp_band_to_rows(previous, plan.layout.rows());
    if bands_same_range(clamped_previous, current) {
        return None;
    }
    Some(union_bands(clamped_previous, current, CellOwner::Transcript))
}

/// Why terminal rows must be repainted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameInvalidationReason {
    /// Terminal dimensions changed.
    Resize,
    /// The frame-owned row band changed.
    OwnedBandChange,
    /// The viewport moved to a different anchor.
    ViewportReanchor,
    /// The terminal scrolled.
    TerminalScroll,
    /// An external operation cleared terminal content.
    ExternalClear,
    /// Command output visibility changed.
    ToggleCommandOutput,
    /// A terminal write completed only partially.
    PartialWrite,
    /// Feeding the terminal shadow failed.
    ShadowFeedFailure,
    /// Diagnostic recovery cleared the terminal.
    DiagnosticWipe,
    /// A reserved blank gap must be cleared.
    ReservedGapClear,
}

/// Returns the precedence of an invalidation reason.
#[must_use]
pub const fn frame_invalidation_severity(reason: FrameInvalidationReason) -> u8 {
    match reason {
        FrameInvalidationReason::ReservedGapClear => 0,
        FrameInvalidationReason::ExternalClear | FrameInvalidationReason::ToggleCommandOutput => 1,
        FrameInvalidationReason::OwnedBandChange | FrameInvalidationReason::ViewportReanchor => 2,
        FrameInvalidationReason::TerminalScroll => 3,
        FrameInvalidationReason::Resize => 4,
        FrameInvalidationReason::PartialWrite => 5,
        FrameInvalidationReason::ShadowFeedFailure => 6,
        FrameInvalidationReason::DiagnosticWipe => 7,
    }
}

/// Returns the more severe reason, preferring `a` when severities tie.
#[must_use]
pub const fn more_severe_frame_invalidation(
    a: FrameInvalidationReason,
    b: FrameInvalidationReason,
) -> FrameInvalidationReason {
    if frame_invalidation_severity(a) >= frame_invalidation_severity(b) {
        a
    } else {
        b
    }
}

/// One inclusive row range that must be repainted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameInvalidationRange {
    /// Cause of the invalidation.
    pub reason: FrameInvalidationReason,
    /// First invalidated row.
    pub top: u16,
    /// Last invalidated row.
    pub bottom: u16,
}

mod constants;
use constants::EMPTY_INVALIDATION_RANGE;
pub use constants::MAX_FRAME_INVALIDATION_RANGES;

/// Error returned when an invalidation set is at capacity.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum FrameInvalidationError {
    /// The fixed-capacity invalidation set cannot accept another range.
    #[error("too many frame invalidations")]
    TooManyFrameInvalidations,
}

/// A fixed-capacity collection of frame invalidations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameInvalidationSet {
    /// Backing storage. Only the prefix selected by `len` is meaningful.
    pub items: [FrameInvalidationRange; MAX_FRAME_INVALIDATION_RANGES],
    /// Number of meaningful entries in `items`.
    pub len: u8,
}

impl Default for FrameInvalidationSet {
    fn default() -> Self {
        Self::empty()
    }
}

impl FrameInvalidationSet {
    /// Builds an empty invalidation set.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            items: [EMPTY_INVALIDATION_RANGE; MAX_FRAME_INVALIDATION_RANGES],
            len: 0,
        }
    }

    /// Appends one range or reports that the set is full.
    pub fn append(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        if usize::from(self.len) >= MAX_FRAME_INVALIDATION_RANGES {
            return Err(FrameInvalidationError::TooManyFrameInvalidations);
        }
        self.items[usize::from(self.len)] = range;
        self.len += 1;
        Ok(())
    }

    /// Replaces all entries with one range.
    pub fn replace_with(&mut self, range: FrameInvalidationRange) {
        self.items[0] = range;
        self.len = 1;
    }

    /// Collapses this set and an incoming range into one bounding range.
    #[must_use]
    pub fn collapsed_with(self, incoming: FrameInvalidationRange) -> FrameInvalidationRange {
        let mut collapsed = incoming;
        for range in self.ranges() {
            collapsed.reason = more_severe_frame_invalidation(collapsed.reason, range.reason);
            collapsed.top = collapsed.top.min(range.top);
            collapsed.bottom = collapsed.bottom.max(range.bottom);
        }
        collapsed
    }

    /// Appends a range, collapsing the full set when it is at capacity.
    ///
    /// Returns the collapsed replacement when capacity forced a collapse.
    pub fn append_or_collapse(&mut self, range: FrameInvalidationRange) -> Option<FrameInvalidationRange> {
        match self.append(range) {
            Ok(()) => None,
            Err(FrameInvalidationError::TooManyFrameInvalidations) => {
                let collapsed = self.collapsed_with(range);
                self.replace_with(collapsed);
                Some(collapsed)
            }
        }
    }

    /// Returns the tracked ranges.
    #[must_use]
    pub fn ranges(&self) -> &[FrameInvalidationRange] {
        &self.items[..usize::from(self.len)]
    }

    /// Returns whether no invalidations are tracked.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Returns the most severe tracked invalidation reason.
    #[must_use]
    pub fn dominant_reason(self) -> Option<FrameInvalidationReason> {
        let mut ranges = self.ranges().iter();
        let mut reason = ranges.next()?.reason;
        for range in ranges {
            reason = more_severe_frame_invalidation(reason, range.reason);
        }
        Some(reason)
    }
}

/// Controls which transcript rows a repaint window includes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameRepaintWindowOptions {
    /// Whether all transcript rows are repainted.
    pub include_transcript: bool,
    /// Transcript rows retained from the prior frame.
    pub retained_transcript_band: FrameBand,
}

impl Default for FrameRepaintWindowOptions {
    fn default() -> Self {
        Self {
            include_transcript: true,
            retained_transcript_band: FrameBand::empty(CellOwner::Transcript),
        }
    }
}

/// The normalized set of rows repainted for one frame.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameRepaintWindow {
    /// Merged repaint ranges.
    pub set: FrameInvalidationSet,
}

impl FrameRepaintWindow {
    /// Builds the repaint window for a paint plan.
    #[must_use]
    pub fn from_plan(plan: PaintPlan, options: FrameRepaintWindowOptions) -> Self {
        let mut window = Self::default();
        let transcript_exclusion = transcript_exclusion(options, plan);
        if transcript_exclusion.is_empty() {
            if options.include_transcript {
                window.append_band(plan.transcript_band);
            }
        } else {
            window.append_band_excluding(plan.transcript_band, transcript_exclusion);
        }
        window.append_band(plan.blank_band);
        window.append_band(plan.activity_band);
        window.append_band(plan.footer_gap_band);
        window.append_band(plan.footer_band);
        for range in plan.invalidation.ranges() {
            window.append_invalidation_range(plan, options, *range);
        }
        window
    }

    /// Validates repaint geometry against the paint plan.
    pub fn validate(self, plan: PaintPlan) -> Result<(), PaintPlanError> {
        for range in self.ranges() {
            if range.top == 0 || range.bottom == 0 || range.bottom < range.top || range.bottom > plan.layout.rows() {
                return Err(PaintPlanError::InvalidInvalidationRange);
            }
            if range_intersects_band(*range, plan.preserved_band) {
                return Err(PaintPlanError::InvalidBand);
            }
        }
        Ok(())
    }

    /// Returns the normalized repaint ranges.
    #[must_use]
    pub fn ranges(&self) -> &[FrameInvalidationRange] {
        self.set.ranges()
    }

    /// Returns whether no rows need repainting.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.set.is_empty()
    }

    /// Collapses repaint ranges into one retry invalidation.
    #[must_use]
    pub fn retry_invalidations(&self, reason: FrameInvalidationReason) -> FrameInvalidationSet {
        let repaint_ranges = self.ranges();
        if repaint_ranges.is_empty() {
            return FrameInvalidationSet::empty();
        }
        let mut retry = FrameInvalidationRange {
            reason,
            top: repaint_ranges[0].top,
            bottom: repaint_ranges[0].bottom,
        };
        for range in &repaint_ranges[1..] {
            retry.top = retry.top.min(range.top);
            retry.bottom = retry.bottom.max(range.bottom);
        }
        let mut invalidations = FrameInvalidationSet::empty();
        invalidations.replace_with(retry);
        invalidations
    }

    fn append_band(&mut self, band: FrameBand) {
        if band.is_empty() {
            return;
        }
        self.append_range(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: band.top,
            bottom: band.bottom,
        });
    }

    fn append_band_excluding(&mut self, band: FrameBand, excluded: FrameBand) {
        if band.is_empty() {
            return;
        }
        let mut segments = [EMPTY_INVALIDATION_RANGE; 4];
        segments[0] = FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: band.top,
            bottom: band.bottom,
        };
        let len = exclude_band_from_ranges(&mut segments, 1, excluded);
        for segment in &segments[..len] {
            self.append_range(*segment);
        }
    }

    fn append_range(&mut self, range: FrameInvalidationRange) {
        if range.top == 0 || range.bottom == 0 || range.bottom < range.top {
            return;
        }
        let mut merged = range;
        let mut index = 0;
        while index < usize::from(self.set.len) {
            let existing = self.set.items[index];
            if !ranges_touch_or_overlap(existing, merged) {
                index += 1;
                continue;
            }
            merged.reason = more_severe_frame_invalidation(existing.reason, merged.reason);
            merged.top = existing.top.min(merged.top);
            merged.bottom = existing.bottom.max(merged.bottom);
            remove_range_at(&mut self.set, index);
        }
        self.set.append_or_collapse(merged);
    }

    fn append_invalidation_range(
        &mut self,
        plan: PaintPlan,
        options: FrameRepaintWindowOptions,
        range: FrameInvalidationRange,
    ) {
        let mut segments = [EMPTY_INVALIDATION_RANGE; 4];
        segments[0] = range;
        let mut len = 1;
        len = exclude_band_from_ranges(&mut segments, len, plan.preserved_band);
        len = exclude_band_from_ranges(&mut segments, len, transcript_exclusion(options, plan));
        for segment in &segments[..len] {
            self.append_range(*segment);
        }
    }
}

fn transcript_exclusion(options: FrameRepaintWindowOptions, plan: PaintPlan) -> FrameBand {
    if !options.retained_transcript_band.is_empty() {
        return options.retained_transcript_band;
    }
    if !options.include_transcript {
        return plan.transcript_band;
    }
    FrameBand::empty(CellOwner::Transcript)
}

/// Desired cursor position after painting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameCursorTarget {
    /// One-based cursor row.
    pub row: u16,
    /// One-based cursor column.
    pub col: u16,
    /// Whether the cursor is visible.
    pub visible: bool,
}

/// Receipt from painting transcript rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptPaintResult {
    /// Number of rows painted.
    pub painted_rows: u16,
    /// First painted row.
    pub first_row: u16,
    /// Last painted row.
    pub last_row: u16,
    /// First row that subsequent streaming output may replace.
    pub replaceable_start_row: u16,
}

/// Receipt from painting activity content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActivityPaintResult {
    /// Whether activity content was painted.
    pub painted: bool,
    /// Activity row.
    pub row: u16,
    /// Whether activity was painted as an overlay.
    pub overlay: bool,
}

/// Source of rows reserved above the footer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FooterReservationSource {
    /// No footer reservation.
    None,
    /// Reservation derived from footer layout.
    FooterLayout,
    /// Reservation derived from transient activity.
    TransientActivity,
    /// Reservation derived from an idle footer gap.
    IdleFooterGap,
    /// Reservation derived while reflowing after resize.
    ResizeReflow,
}

/// Receipt from painting footer rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FooterPaintResult {
    /// Number of rows painted.
    pub painted_rows: u16,
    /// First footer row.
    pub top_row: u16,
    /// Resulting cursor row.
    pub cursor_row: u16,
    /// Resulting cursor column.
    pub cursor_col: u16,
}

/// A paint plan violates frame geometry or ownership rules.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum PaintPlanError {
    /// General paint-plan geometry is inconsistent.
    #[error("invalid paint plan")]
    InvalidPaintPlan,
    /// The terminal has a zero row or column dimension.
    #[error("invalid terminal dimensions")]
    InvalidTerminalDimensions,
    /// The terminal cannot hold the requested layout.
    #[error("terminal too small")]
    TerminalTooSmallError,
    /// A frame band is malformed or has the wrong owner.
    #[error("invalid frame band")]
    InvalidBand,
    /// Two frame bands overlap.
    #[error("frame bands overlap")]
    BandOverlap,
    /// Activity placement and ownership disagree.
    #[error("invalid activity placement")]
    InvalidActivityPlacement,
    /// An invalidation range is malformed or outside its allowed rows.
    #[error("invalid frame invalidation range")]
    InvalidInvalidationRange,
    /// The visible cursor target is outside the terminal.
    #[error("cursor target is out of bounds")]
    CursorOutOfBounds,
}

/// Complete geometry and repaint policy for one terminal frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PaintPlan {
    /// Terminal layout.
    pub layout: Layout,
    /// Selected transcript viewport.
    pub viewport: ViewportSelection,
    /// Resolved footer rows.
    pub footer: FooterRows,
    /// Resolved activity placement.
    pub activity: ActivityPlacement,
    /// Shell rows retained above the frame.
    pub preserved_band: FrameBand,
    /// Transcript-owned rows.
    pub transcript_band: FrameBand,
    /// Blank frame-owned rows.
    pub blank_band: FrameBand,
    /// Activity-owned rows.
    pub activity_band: FrameBand,
    /// Blank rows between activity and footer.
    pub footer_gap_band: FrameBand,
    /// Footer-owned rows.
    pub footer_band: FrameBand,
    /// Explicit repaint invalidations.
    pub invalidation: FrameInvalidationSet,
    /// Whether footer cleanup may be skipped.
    pub footer_clean_allowed: bool,
    /// Whether painting uses synchronized terminal updates.
    pub synchronized_update: bool,
    /// Desired cursor state after painting.
    pub cursor_target: Option<FrameCursorTarget>,
    /// Source of footer row reservation.
    pub footer_reservation_source: FooterReservationSource,
    /// Rows reserved at the bottom of transcript space.
    pub bottom_reserved_rows: u16,
    /// Whether existing scrollback is preserved.
    pub preserve_scrollback: bool,
    /// Whether painting resets the terminal.
    pub reset_terminal: bool,
}

impl PaintPlan {
    /// Validates all geometry, ownership, invalidations, and cursor bounds.
    pub fn validate(self) -> Result<(), PaintPlanError> {
        if self.layout.rows() == 0 || self.layout.cols() == 0 {
            return Err(PaintPlanError::InvalidTerminalDimensions);
        }
        if self.viewport.top_row == 0
            || self.viewport.bottom_row < self.viewport.top_row
            || self.viewport.bottom_row > self.layout.rows()
            || self.viewport.last_visible_row > self.layout.rows()
            || self.footer.top == 0
            || self.footer.top > self.layout.rows()
            || self.footer.hint < self.footer.top
        {
            return Err(PaintPlanError::InvalidPaintPlan);
        }

        validate_band_in_layout(self.layout, self.preserved_band, CellOwner::PreservedShell, true)?;
        validate_band_in_layout(self.layout, self.transcript_band, CellOwner::Transcript, true)?;
        validate_band_in_layout(self.layout, self.blank_band, CellOwner::Gap, true)?;
        validate_band_in_layout(self.layout, self.activity_band, CellOwner::Activity, true)?;
        validate_band_in_layout(self.layout, self.footer_gap_band, CellOwner::Gap, true)?;
        validate_footer_band(self.layout, self.footer, self.footer_band)?;

        reject_band_overlap(self.preserved_band, self.transcript_band)?;
        reject_band_overlap(self.preserved_band, self.blank_band)?;
        reject_band_overlap(self.preserved_band, self.activity_band)?;
        reject_band_overlap(self.preserved_band, self.footer_gap_band)?;
        reject_band_overlap(self.preserved_band, self.footer_band)?;
        reject_band_overlap(self.transcript_band, self.blank_band)?;
        reject_band_overlap(self.transcript_band, self.activity_band)?;
        reject_band_overlap(self.transcript_band, self.footer_gap_band)?;
        reject_band_overlap(self.transcript_band, self.footer_band)?;
        reject_band_overlap(self.blank_band, self.activity_band)?;
        reject_band_overlap(self.blank_band, self.footer_gap_band)?;
        reject_band_overlap(self.blank_band, self.footer_band)?;
        reject_band_overlap(self.activity_band, self.footer_gap_band)?;
        reject_band_overlap(self.footer_band, self.activity_band)?;
        reject_band_overlap(self.footer_gap_band, self.footer_band)?;

        self.validate_activity_placement()?;
        validate_invalidation_ranges(self)?;
        if let Some(cursor) = self.cursor_target {
            validate_cursor(self.layout, cursor)?;
        }
        Ok(())
    }

    fn validate_activity_placement(self) -> Result<(), PaintPlanError> {
        match self.activity {
            ActivityPlacement::None => {
                if !self.activity_band.is_empty() {
                    return Err(PaintPlanError::InvalidActivityPlacement);
                }
            }
            ActivityPlacement::TransientRow { row, tool_row, .. } => {
                if row == 0 || row > self.layout.rows() || !self.activity_band.contains_row(row) {
                    return Err(PaintPlanError::InvalidActivityPlacement);
                }
                if let Some(tool_row) = tool_row
                    && (tool_row == 0
                        || tool_row.saturating_add(2) != row
                        || !self.activity_band.contains_row(tool_row))
                {
                    return Err(PaintPlanError::InvalidActivityPlacement);
                }
                if self.activity.transcript_reservation_rows() == 0 {
                    return Err(PaintPlanError::InvalidActivityPlacement);
                }
            }
            ActivityPlacement::OverlayEntry(row) => {
                if row == 0
                    || row > self.layout.rows()
                    || !self.transcript_band.contains_row(row)
                    || !self.activity_band.is_empty()
                {
                    return Err(PaintPlanError::InvalidActivityPlacement);
                }
            }
        }
        Ok(())
    }
}

/// Validates a band owner and geometry against a terminal layout.
pub fn validate_band_in_layout(
    layout: Layout,
    band: FrameBand,
    expected_owner: CellOwner,
    allow_empty: bool,
) -> Result<(), PaintPlanError> {
    if band.owner != expected_owner {
        return Err(PaintPlanError::InvalidBand);
    }
    if band.is_empty() {
        return if allow_empty {
            Ok(())
        } else {
            Err(PaintPlanError::InvalidBand)
        };
    }
    if band.top == 0 || band.bottom == 0 || band.bottom < band.top || band.bottom > layout.rows() {
        return Err(PaintPlanError::InvalidBand);
    }
    Ok(())
}

/// Returns whether two non-empty row bands overlap.
#[must_use]
pub const fn bands_overlap(a: FrameBand, b: FrameBand) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a.bottom >= b.top && b.bottom >= a.top
}

fn reject_band_overlap(a: FrameBand, b: FrameBand) -> Result<(), PaintPlanError> {
    if bands_overlap(a, b) {
        return Err(PaintPlanError::BandOverlap);
    }
    Ok(())
}

/// Validates that a footer band matches resolved footer rows.
pub fn validate_footer_band(layout: Layout, footer: FooterRows, band: FrameBand) -> Result<(), PaintPlanError> {
    if band.is_empty() {
        return if footer.total_rows == 0 {
            Ok(())
        } else {
            Err(PaintPlanError::InvalidBand)
        };
    }
    validate_band_in_layout(layout, band, CellOwner::Footer, false)?;
    if band.top != footer.top || band.bottom != footer.hint.min(layout.rows()) {
        return Err(PaintPlanError::InvalidBand);
    }
    Ok(())
}

/// Validates one invalidation range against a paint plan.
pub fn validate_invalidation_range(plan: PaintPlan, range: FrameInvalidationRange) -> Result<(), PaintPlanError> {
    if range.top == 0 || range.bottom == 0 || range.bottom < range.top || range.bottom > plan.layout.rows() {
        return Err(PaintPlanError::InvalidInvalidationRange);
    }
    match range.reason {
        FrameInvalidationReason::DiagnosticWipe
        | FrameInvalidationReason::ReservedGapClear
        | FrameInvalidationReason::TerminalScroll
        | FrameInvalidationReason::ViewportReanchor => return Ok(()),
        FrameInvalidationReason::Resize
        | FrameInvalidationReason::OwnedBandChange
        | FrameInvalidationReason::ExternalClear
        | FrameInvalidationReason::ToggleCommandOutput
        | FrameInvalidationReason::PartialWrite
        | FrameInvalidationReason::ShadowFeedFailure => {}
    }
    if invalidation_intersects_owned_band(plan, range) {
        return Ok(());
    }
    Err(PaintPlanError::InvalidInvalidationRange)
}

/// Returns whether an invalidation intersects any frame-owned band.
#[must_use]
pub const fn invalidation_intersects_owned_band(plan: PaintPlan, range: FrameInvalidationRange) -> bool {
    range_intersects_band(range, plan.transcript_band)
        || range_intersects_band(range, plan.blank_band)
        || range_intersects_band(range, plan.footer_band)
        || range_intersects_band(range, plan.activity_band)
        || range_intersects_band(range, plan.footer_gap_band)
}

fn validate_invalidation_ranges(plan: PaintPlan) -> Result<(), PaintPlanError> {
    for range in plan.invalidation.ranges() {
        validate_invalidation_range(plan, *range)?;
    }
    Ok(())
}

const fn range_intersects_band(range: FrameInvalidationRange, band: FrameBand) -> bool {
    if band.is_empty() {
        return false;
    }
    range.bottom >= band.top && range.top <= band.bottom
}

const fn ranges_touch_or_overlap(a: FrameInvalidationRange, b: FrameInvalidationRange) -> bool {
    a.bottom.saturating_add(1) >= b.top && b.bottom.saturating_add(1) >= a.top
}

fn remove_range_at(set: &mut FrameInvalidationSet, index: usize) {
    let len = usize::from(set.len);
    for position in index..len.saturating_sub(1) {
        set.items[position] = set.items[position + 1];
    }
    set.len -= 1;
}

fn exclude_band_from_ranges(ranges: &mut [FrameInvalidationRange; 4], len: usize, band: FrameBand) -> usize {
    if band.is_empty() || len == 0 {
        return len;
    }
    let mut next = [EMPTY_INVALIDATION_RANGE; 4];
    let mut next_len = 0;
    for range in &ranges[..len] {
        if range.bottom < band.top || range.top > band.bottom {
            next[next_len] = *range;
            next_len += 1;
            continue;
        }
        if range.top < band.top {
            next[next_len] = FrameInvalidationRange {
                reason: range.reason,
                top: range.top,
                bottom: band.top - 1,
            };
            next_len += 1;
        }
        if range.bottom > band.bottom {
            next[next_len] = FrameInvalidationRange {
                reason: range.reason,
                top: band.bottom + 1,
                bottom: range.bottom,
            };
            next_len += 1;
        }
    }
    ranges[..next_len].copy_from_slice(&next[..next_len]);
    next_len
}

const fn bands_same_range(a: FrameBand, b: FrameBand) -> bool {
    a.top == b.top && a.bottom == b.bottom
}

const fn clamp_band_to_rows(band: FrameBand, rows: u16) -> FrameBand {
    if band.is_empty() || rows == 0 || band.top > rows {
        return FrameBand::empty(band.owner);
    }
    FrameBand {
        top: band.top,
        bottom: if band.bottom < rows { band.bottom } else { rows },
        owner: band.owner,
    }
}

fn union_bands(a: FrameBand, b: FrameBand, owner: CellOwner) -> FrameBand {
    let mut top = 0;
    let mut bottom = 0;
    include_band(&mut top, &mut bottom, a);
    include_band(&mut top, &mut bottom, b);
    if top == 0 {
        return FrameBand::empty(owner);
    }
    FrameBand { top, bottom, owner }
}

fn include_band(top: &mut u16, bottom: &mut u16, band: FrameBand) {
    if band.is_empty() {
        return;
    }
    if *top == 0 || band.top < *top {
        *top = band.top;
    }
    if band.bottom > *bottom {
        *bottom = band.bottom;
    }
}

/// Validates a visible cursor target against the terminal layout.
pub fn validate_cursor(layout: Layout, cursor: FrameCursorTarget) -> Result<(), PaintPlanError> {
    if !cursor.visible {
        return Ok(());
    }
    if cursor.row == 0 || cursor.row > layout.rows() || cursor.col == 0 || cursor.col > layout.cols() {
        return Err(PaintPlanError::CursorOutOfBounds);
    }
    Ok(())
}

/// Returns the last transcript row before footer and activity reservations.
#[must_use]
pub const fn transcript_bottom_limit(footer_top: u16, activity: ActivityPlacement, bottom_reserved_rows: u16) -> u16 {
    if footer_top <= 1 {
        return 0;
    }
    let mut bottom = footer_top - 1;
    if let Some(reserved_top) = activity.reserved_top_row() {
        if reserved_top <= 1 {
            return 0;
        }
        let activity_bottom = reserved_top - 1;
        if activity_bottom < bottom {
            bottom = activity_bottom;
        }
    } else if bottom_reserved_rows > 0 {
        if bottom_reserved_rows >= bottom {
            return 0;
        }
        bottom -= bottom_reserved_rows;
    }
    bottom
}

#[cfg(test)]
mod tests;
