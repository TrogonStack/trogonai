use trogon_team::ChannelScope;
use trogon_team_service::TeamServiceError as Error;

use super::super::constants::CHANNEL_PAGE_LIMIT;

/// How ListChannels should bound already-sorted store discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PageMode {
    /// Unpaged callers still see at most [`CHANNEL_PAGE_LIMIT`] channels.
    Legacy,
    /// Explicit keyset page: ascending channel id, exclusive after cursor.
    Keyset {
        page_size: usize,
        after_channel_id: Option<String>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ChannelPage {
    pub(super) channel_ids: Vec<String>,
    pub(super) next_after_channel_id: Option<String>,
}

/// Reject after without size, zero/oversized pages, and invalid channel cursors.
///
/// The cursor is only a position marker. It never grants membership and need
/// not name a currently visible channel, but it must be a valid channel id
/// under the caller's tenant/project/team scope.
pub(super) fn parse_page(
    tenant: &str,
    project: &str,
    team: &str,
    page_size: Option<u32>,
    after_channel_id: Option<String>,
) -> Result<PageMode, Error> {
    match (page_size, after_channel_id) {
        (None, None) => Ok(PageMode::Legacy),
        (None, Some(_)) => Err(Error::InvalidInput),
        (Some(size), after) => {
            let page_size = usize::try_from(size).map_err(|_| Error::InvalidInput)?;
            if !(1..=CHANNEL_PAGE_LIMIT).contains(&page_size) {
                return Err(Error::InvalidInput);
            }
            let after_channel_id = match after {
                None => None,
                Some(id) => {
                    ChannelScope::new(tenant, project, team, &id).map_err(|_| Error::InvalidInput)?;
                    Some(id)
                }
            };
            Ok(PageMode::Keyset {
                page_size,
                after_channel_id,
            })
        }
    }
}

/// ChannelJetStreamStore already returns sorted IDs strictly after the cursor.
/// Keep only one page and continue at the last emitted id when more remain.
pub(super) fn take_page(channel_ids: Vec<String>, page_size: usize) -> ChannelPage {
    let has_more = channel_ids.len() > page_size;
    let channel_ids = channel_ids.into_iter().take(page_size).collect::<Vec<_>>();
    let next_after_channel_id = channel_ids.last().filter(|_| has_more).cloned();
    ChannelPage {
        channel_ids,
        next_after_channel_id,
    }
}
