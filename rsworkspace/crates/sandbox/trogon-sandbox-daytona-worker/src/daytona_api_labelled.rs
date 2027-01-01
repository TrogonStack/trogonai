//! Listing sandboxes by label on the Daytona control plane, so a sandbox whose id was never recorded can be found.

use std::collections::BTreeMap;

use reqwest::Method;
use serde::Deserialize;

use crate::constants::{LIST_PAGE_LIMIT, MAX_LIST_PAGES};
use crate::{DaytonaApi, DaytonaApiError, SandboxRecord};

/// One page of `GET /sandboxes/search`.
#[derive(Deserialize)]
struct SandboxPage {
    sandboxes: Vec<SandboxRecord>,
    #[serde(default)]
    next_cursor: Option<String>,
}

impl DaytonaApi {
    /// Includes failed and deleting sandboxes. Recheck every label on each result so an ignored filter never
    /// selects another lease's sandbox. Daytona's index can lag behind a new create.
    pub async fn list_labelled_sandboxes(
        &self,
        labels: &BTreeMap<String, String>,
    ) -> Result<Vec<SandboxRecord>, DaytonaApiError> {
        let filter = serde_json::to_string(labels).map_err(DaytonaApiError::unexpected)?;
        let limit = LIST_PAGE_LIMIT.to_string();
        let mut found = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut query = vec![("labels", filter.as_str()), ("limit", limit.as_str())];
            if let Some(cursor) = cursor.as_deref() {
                query.push(("cursor", cursor));
            }
            let bytes = Self::send(self.control(Method::GET, "/sandboxes/search").query(&query)).await?;
            let page: SandboxPage = Self::parse(&bytes)?;
            found.extend(
                page.sandboxes
                    .into_iter()
                    .filter(|sandbox| sandbox.is_live() && sandbox.carries(labels)),
            );
            cursor = page.next_cursor.filter(|next| !next.is_empty());
            if cursor.is_none() {
                return Ok(found);
            }
        }
        Err(DaytonaApiError::Transport(
            "Daytona kept paging the labelled sandbox list".to_owned(),
        ))
    }
}
