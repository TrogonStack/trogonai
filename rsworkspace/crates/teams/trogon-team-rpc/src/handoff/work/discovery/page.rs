use trogon_team_service::TeamServiceError as Error;

use super::super::super::{constants::ELIGIBLE_PAGE_LIMIT, opaque};

/// How ListEligibleWork should slice already-filtered eligible offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PageMode {
    /// Unpaged callers still see at most [`ELIGIBLE_PAGE_LIMIT`] offers.
    Legacy,
    /// Explicit keyset page: ascending task id, exclusive after cursor.
    Keyset {
        page_size: usize,
        after_task_id: Option<String>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct OfferPage<'a, T> {
    pub(super) views: &'a [T],
    pub(super) next_after_task_id: Option<String>,
}

/// Reject after without size, zero/oversized pages, and non-opaque cursors.
///
/// The cursor is only a position marker. It never grants eligibility or
/// readiness and need not name a currently visible task.
pub(super) fn parse_page(page_size: Option<u32>, after_task_id: Option<String>) -> Result<PageMode, Error> {
    match (page_size, after_task_id) {
        (None, None) => Ok(PageMode::Legacy),
        (None, Some(_)) => Err(Error::InvalidInput),
        (Some(size), after) => {
            let page_size = usize::try_from(size).map_err(|_| Error::InvalidInput)?;
            if !(1..=ELIGIBLE_PAGE_LIMIT).contains(&page_size) {
                return Err(Error::InvalidInput);
            }
            let after_task_id = match after {
                None => None,
                Some(id) if opaque(&id) => Some(id),
                Some(_) => return Err(Error::InvalidInput),
            };
            Ok(PageMode::Keyset {
                page_size,
                after_task_id,
            })
        }
    }
}

/// WorkJetStreamStore lists tasks in ascending ID order. Filtering preserves
/// that order, so the cursor only needs to search the visible slice.
pub(super) fn select_page<T>(
    views: &[T],
    mode: PageMode,
    task_id: impl Fn(&T) -> &str,
) -> Result<OfferPage<'_, T>, Error> {
    let (size, after) = match mode {
        PageMode::Legacy if views.len() > ELIGIBLE_PAGE_LIMIT => return Err(Error::HistoryLimit),
        PageMode::Legacy => (ELIGIBLE_PAGE_LIMIT, None),
        PageMode::Keyset {
            page_size,
            after_task_id,
        } => (page_size, after_task_id),
    };
    let start = after
        .as_deref()
        .map_or(0, |id| views.partition_point(|view| task_id(view) <= id));
    let remaining = &views[start..];
    let (visible, rest) = remaining.split_at(size.min(remaining.len()));
    let next_after_task_id = visible
        .last()
        .filter(|_| !rest.is_empty())
        .map(|view| task_id(view).to_owned());
    Ok(OfferPage {
        views: visible,
        next_after_task_id,
    })
}
