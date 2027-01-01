use chrono::{DateTime, Utc};
use reqwest::Method;
use serde::{Deserialize, Serialize};

use crate::safe_id::safe_id;
use crate::{DaytonaApi, DaytonaApiError};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Operation {
    Toolbox,
    Ssh,
}

#[derive(Serialize)]
struct Mint {
    operations: [Operation; 1],
    ports: [u16; 0],
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl_seconds: Option<u32>,
}

#[derive(Deserialize)]
struct Minted {
    access_token: String,
    expires_at: String,
    token_type: String,
    operations: [Operation; 1],
    #[serde(rename = "ports")]
    _ports: [u16; 0],
}

pub(crate) struct SandboxAccessToken {
    pub(crate) value: String,
    pub(crate) expires_at: i64,
}

fn unexpected_token() -> DaytonaApiError {
    DaytonaApiError::Transport("invalid or incorrectly scoped sandbox access token".to_owned())
}

impl DaytonaApi {
    pub(crate) async fn mint_access(
        &self,
        id: &str,
        operation: Operation,
        ttl_seconds: Option<u32>,
    ) -> Result<SandboxAccessToken, DaytonaApiError> {
        safe_id(id, "sandbox id")?;
        let call = self.control(Method::POST, &format!("/sandboxes/{id}/access-token"));
        let bytes = Self::send(call.json(&Mint {
            operations: [operation],
            ports: [],
            ttl_seconds,
        }))
        .await?;
        let minted: Minted = serde_json::from_slice(&bytes).map_err(|_| unexpected_token())?;
        let expires_at = DateTime::parse_from_rfc3339(&minted.expires_at)
            .map_err(|_| unexpected_token())?
            .timestamp();
        if minted.token_type != "Bearer"
            || minted.operations != [operation]
            || minted.access_token.is_empty()
            || !minted
                .access_token
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && byte != b'@')
            || expires_at <= Utc::now().timestamp()
        {
            return Err(unexpected_token());
        }
        Ok(SandboxAccessToken {
            value: minted.access_token,
            expires_at,
        })
    }
}
