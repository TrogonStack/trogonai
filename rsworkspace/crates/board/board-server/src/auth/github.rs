use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::board::GithubIdentity;
use serde::Deserialize;
use serde_json::Value;

pub(super) const ISSUER: &str = "https://token.actions.githubusercontent.com";

pub(super) fn payload(bearer: &str) -> Option<Value> {
    let (_, remainder) = bearer.split_once('.')?;
    let (payload, _) = remainder.split_once('.')?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    (claims.get("iss")?.as_str()? == ISSUER).then_some(claims)
}

#[derive(Deserialize)]
struct Claims {
    repository: String,
    repository_id: RepositoryId,
    workflow_ref: Option<String>,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    event_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RepositoryId {
    Text(String),
    Number(u64),
}

/// Call only after the GitHub issuer verifier accepted the same compact token.
pub(super) fn identity(payload: Value) -> Option<GithubIdentity> {
    let claims: Claims = serde_json::from_value(payload).ok()?;
    let repository_id = match claims.repository_id {
        RepositoryId::Text(id) => id.parse::<u64>().ok()?,
        RepositoryId::Number(id) => id,
    };
    let (owner, name) = claims.repository.split_once('/')?;
    let valid_part = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    };
    if repository_id == 0 || !valid_part(owner) || !valid_part(name) {
        return None;
    }
    Some(GithubIdentity {
        repository: claims.repository,
        repository_id: repository_id.to_string(),
        workflow_ref: claims.workflow_ref,
        git_ref: claims.git_ref,
        event: claims.event_name,
    })
}
