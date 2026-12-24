//! Listing sandboxes by label on the Daytona control plane, so a sandbox whose id was never recorded can be found.

use std::collections::BTreeMap;

use reqwest::Method;
use serde::Deserialize;

use crate::constants::{LIST_PAGE_LIMIT, MAX_LIST_PAGES};
use crate::{DaytonaApi, DaytonaApiError, SandboxRecord};

/// One page of `GET /sandbox`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SandboxPage {
    items: Vec<SandboxRecord>,
    #[serde(default)]
    next_cursor: Option<String>,
}

impl DaytonaApi {
    /// Every sandbox that carries all of `labels` and is not already on its way out, over every page. Errored
    /// sandboxes count, since they still exist; one whose deletion Daytona accepted does not. The labels are checked
    /// again on each answer, so a filter Daytona ignored never hands back someone else's sandbox. Daytona serves this
    /// list eventually consistently, so a sandbox made a moment ago may be missing from it.
    pub async fn list_labelled_sandboxes(
        &self,
        labels: &BTreeMap<String, String>,
    ) -> Result<Vec<SandboxRecord>, DaytonaApiError> {
        let filter = serde_json::to_string(labels).map_err(DaytonaApiError::unexpected)?;
        let limit = LIST_PAGE_LIMIT.to_string();
        let mut found = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut query = vec![
                ("labels", filter.as_str()),
                ("limit", limit.as_str()),
                ("includeErroredDeleted", "true"),
            ];
            if let Some(cursor) = cursor.as_deref() {
                query.push(("cursor", cursor));
            }
            let bytes = Self::send(self.control(Method::GET, "/sandbox").query(&query)).await?;
            let page: SandboxPage = Self::parse(&bytes)?;
            found.extend(
                page.items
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
