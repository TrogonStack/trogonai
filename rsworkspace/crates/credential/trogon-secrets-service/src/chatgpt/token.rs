use std::time::Duration;

use reqwest::{RequestBuilder, Response, StatusCode, header};
use serde::{Deserialize, de::DeserializeOwned};
use time::OffsetDateTime;
use trogon_std::SecretString;
use zeroize::Zeroizing;

use super::{ChatGpt, Error, Grant, RESOURCE, Registration};

const DOCUMENT_LIMIT: usize = 256 * 1024;
const REQUIRED: [&str; 2] = ["resource.invoke", "chatgpt.tokens.use.direct"];

#[derive(Deserialize)]
struct Reply {
    token_type: String,
    access_token: SecretString,
    #[serde(default, deserialize_with = "super::present")]
    refresh_token: Option<SecretString>,
    expires_in: i64,
    earliest_refresh_at: Option<RefreshTime>,
    #[serde(default, deserialize_with = "super::present")]
    scope: Option<String>,
    #[serde(default, deserialize_with = "super::present")]
    id_token: Option<SecretString>,
    #[serde(default, deserialize_with = "super::present")]
    client_id: Option<String>,
    #[serde(default, deserialize_with = "super::present")]
    resource: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RefreshTime {
    Unix(i64),
    Rfc3339(String),
}

impl RefreshTime {
    fn unix_seconds(self) -> Result<u64, Error> {
        let at = match self {
            Self::Unix(seconds) => OffsetDateTime::from_unix_timestamp(seconds).map_err(|_| Error::Exchange)?,
            Self::Rfc3339(text) => OffsetDateTime::parse(&text, &time::format_description::well_known::Rfc3339)
                .map_err(|_| Error::Exchange)?,
        };
        // The broker uses whole seconds. Never round a provider's lower bound down.
        let seconds = u64::try_from(at.unix_timestamp()).map_err(|_| Error::Exchange)?;
        Ok(seconds + u64::from(at.nanosecond() != 0))
    }
}

pub(super) async fn document<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, Error> {
    let response = request.send().await.map_err(|_| Error::Exchange)?;
    parse_document(response).await
}

fn content_type(response: &Response) -> Result<&str, Error> {
    let mut types = response.headers().get_all(header::CONTENT_TYPE).iter();
    let mime = types
        .next()
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.split(';').next())
        .ok_or(Error::Exchange)?;
    if types.next().is_some() {
        return Err(Error::Exchange);
    }
    Ok(mime.trim())
}

async fn parse_document<T: DeserializeOwned>(response: Response) -> Result<T, Error> {
    let mime = content_type(&response)?;
    if response.status() != StatusCode::OK
        || !(mime.eq_ignore_ascii_case("application/json") || mime.eq_ignore_ascii_case("application/jwk-set+json"))
    {
        return Err(Error::Exchange);
    }
    read_json(response).await
}

async fn read_json<T: DeserializeOwned>(mut response: Response) -> Result<T, Error> {
    if response.content_length().is_some_and(|n| n > DOCUMENT_LIMIT as u64) {
        return Err(Error::Exchange);
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Exchange)? {
        if body.len().saturating_add(chunk.len()) > DOCUMENT_LIMIT {
            return Err(Error::Exchange);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| Error::Exchange)
}

fn retry_after(response: &Response) -> Option<Duration> {
    let mut values = response.headers().get_all(header::RETRY_AFTER).iter();
    let value = values.next()?.to_str().ok()?.trim();
    if values.next().is_some() || value.is_empty() {
        return None;
    }
    let seconds = if value.bytes().all(|b| b.is_ascii_digit()) {
        value.parse::<u64>().unwrap_or(u64::MAX)
    } else {
        let at = OffsetDateTime::parse(value, &time::format_description::well_known::Rfc2822).ok()?;
        u64::try_from(at.unix_timestamp() - OffsetDateTime::now_utc().unix_timestamp()).ok()?
    };
    // A local Console sign-in lasts at most eight hours.
    Some(Duration::from_secs(seconds.min(8 * 3600)))
}

#[derive(Deserialize)]
struct Rejection {
    error: String,
    #[serde(
        default,
        deserialize_with = "super::present",
        alias = "access_token",
        alias = "refresh_token",
        alias = "id_token"
    )]
    credential: Option<serde::de::IgnoredAny>,
}

async fn refresh_rejection(response: Response) -> Error {
    if response.status() == StatusCode::TOO_MANY_REQUESTS {
        return Error::RateLimited {
            retry_after: retry_after(&response),
        };
    }
    if matches!(response.status(), StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED)
        && content_type(&response).is_ok_and(|mime| mime.eq_ignore_ascii_case("application/json"))
        && let Ok(reply) = read_json::<Rejection>(response).await
        && reply.error == "invalid_grant"
        && reply.credential.is_none()
    {
        return Error::InvalidGrant;
    }
    Error::Exchange
}

impl ChatGpt {
    pub async fn refresh(&self, registration: &Registration, refresh: SecretString) -> Result<Grant, Error> {
        registration.validate()?;
        let form = [
            ("grant_type", "refresh_token"),
            ("client_id", registration.client_id.as_str()),
            ("resource", RESOURCE),
            ("refresh_token", refresh.as_str()),
        ];
        self.request_grant(&form, &registration.client_id, Some(registration), None, Some(&refresh))
            .await
    }

    pub(super) async fn request_grant(
        &self,
        form: &[(&str, &str)],
        client: &str,
        existing: Option<&Registration>,
        nonce: Option<&str>,
        previous: Option<&SecretString>,
    ) -> Result<Grant, Error> {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let response = self
            .http
            .post(self.token_endpoint())
            .form(form)
            .send()
            .await
            .map_err(|e| {
                if previous.is_some() && e.is_connect() {
                    Error::Unreachable
                } else {
                    Error::Exchange
                }
            })?;
        if previous.is_some() && response.status() != StatusCode::OK {
            return Err(refresh_rejection(response).await);
        }
        let reply: Reply = parse_document(response).await?;
        if reply.error.is_some()
            || !reply.token_type.eq_ignore_ascii_case("bearer")
            || !reply.access_token.as_str().bytes().all(|b| b.is_ascii_graphic())
            || reply.expires_in <= 0
            || reply.client_id.as_deref().is_some_and(|id| id != client)
            || reply.resource.as_deref().is_some_and(|value| value != RESOURCE)
        {
            return Err(Error::Exchange);
        }
        let expires_at = now.checked_add(reply.expires_in).ok_or(Error::Exchange)?;
        let earliest_refresh_at = reply.earliest_refresh_at.map(RefreshTime::unix_seconds).transpose()?;
        let scopes: Vec<String> = match reply.scope {
            Some(ref value) => value.split_ascii_whitespace().map(str::to_owned).collect(),
            None if previous.is_some() => REQUIRED.into_iter().map(str::to_owned).collect(),
            None => return Err(Error::Permission),
        };
        if !REQUIRED.iter().all(|scope| scopes.iter().any(|item| item == scope)) {
            return Err(Error::Permission);
        }
        let refresh = reply
            .refresh_token
            .or_else(|| previous.cloned())
            .ok_or(Error::Exchange)?;
        let subject_hash = match reply.id_token {
            Some(token) => {
                self.verify_identity(token.as_str(), client, nonce, reply.access_token.as_str())
                    .await?
            }
            None if previous.is_some() => existing.ok_or(Error::Identity)?.subject_hash.clone(),
            None => return Err(Error::Identity),
        };
        if existing.is_some_and(|prior| prior.subject_hash != subject_hash) {
            return Err(Error::AccountMismatch);
        }
        Ok(Grant {
            registration: Registration {
                client_id: client.to_owned(),
                subject_hash,
            },
            access: reply.access_token,
            refresh,
            expires_at,
            earliest_refresh_at,
            scopes,
        })
    }
}
