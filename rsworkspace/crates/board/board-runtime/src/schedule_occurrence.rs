use crate::constants::VERCEL_OCCURRENCE;
use crate::{Family, Store};
use anyhow::Result;
use board_domain::schedule::{ScheduleError, ScheduleEvent, ScheduleState};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ScheduleOccurrence {
    pub id: String,
    pub n: u64,
    pub no_sync: bool,
}

pub(crate) async fn occurrence_header(store: &Store, board: &str, key: Option<&str>) -> Result<Option<String>> {
    let Some((id, _)) = key
        .and_then(|key| key.strip_prefix(VERCEL_OCCURRENCE))
        .and_then(|key| key.split_once('.'))
    else {
        return Ok(None);
    };
    let state = store
        .state::<ScheduleState, ScheduleEvent>(board, Family::Schedule, id)
        .await?;
    let view = state.into_view().ok_or(ScheduleError::Missing)?;
    view.vercel
        .map(|vercel| {
            serde_json::to_string(&ScheduleOccurrence {
                id: view.id,
                n: view.delivered,
                no_sync: vercel.no_sync,
            })
        })
        .transpose()
        .map_err(Into::into)
}
