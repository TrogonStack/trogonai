use chrono::Utc;
use reqwest::header::HeaderValue;

use crate::constants::TOKEN_REFRESH_MARGIN;
use crate::sandbox_access_token::Operation;
use crate::{DaytonaApi, DaytonaApiError, DaytonaEndpoint};

/// A toolbox URL paired only with its own sandbox's short-lived credential.
#[derive(Debug, Clone)]
pub(crate) struct ProxyUrl {
    pub(crate) url: String,
    pub(crate) authorization: HeaderValue,
    expires_at: i64,
}

fn invalid_proxy() -> DaytonaApiError {
    DaytonaApiError::Transport("invalid or missing sandbox toolbox URL".to_owned())
}

impl ProxyUrl {
    pub(crate) async fn discover(api: &DaytonaApi, id: &str) -> Result<Self, DaytonaApiError> {
        let sandbox = api.get_sandbox(id).await?;
        if sandbox.id != id {
            return Err(invalid_proxy());
        }
        let base = sandbox.toolbox_proxy_url.ok_or_else(invalid_proxy)?;
        let base = base.trim_end_matches('/');
        let (scheme, rest) = base.split_once("://").ok_or_else(invalid_proxy)?;
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if authority.is_empty() || authority.contains(['{', '}']) {
            return Err(invalid_proxy());
        }
        let url = if path.contains("{sandbox_id}") || path.contains("{sandboxId}") {
            let path = path.replace("{sandbox_id}", id).replace("{sandboxId}", id);
            format!("{scheme}://{authority}/{path}")
        } else {
            format!("{base}/{id}")
        };
        let endpoint = DaytonaEndpoint::parse(&url).map_err(|_| invalid_proxy())?;
        let access = api.mint_access(id, Operation::Toolbox, None).await?;
        let mut authorization =
            HeaderValue::from_str(&format!("Bearer {}", access.value)).map_err(|_| invalid_proxy())?;
        authorization.set_sensitive(true);
        Ok(Self {
            url: endpoint.as_str().to_owned(),
            authorization,
            expires_at: access.expires_at,
        })
    }

    pub(crate) fn usable(&self) -> bool {
        Utc::now()
            .timestamp()
            .saturating_add_unsigned(TOKEN_REFRESH_MARGIN.as_secs())
            < self.expires_at
    }
}
