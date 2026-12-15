//! The writer publishes only the metadata recovered from active custody history.
//! A retry can confirm the exact same record, never replace one.
use async_nats::header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM};
use async_nats::jetstream::{Context, stream::LastRawMessageErrorKind};
use trogon_decider_nats::require_protected_history;

use super::Error;
use crate::TenantAccount;

const STREAM: &str = "PROVIDER_CREDENTIAL_CUSTODY";
const PREFIX: &str = "model-access.custody.credentials";

// Match the directory's strict record decoding, including duplicate fields.
#[derive(serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Entry {
    tenant: String,
    secret_ref: String,
    parent_node_id: String,
    provider_id: String,
    base_url: String,
    credential_owner: String,
    credential_id: String,
}

pub(super) async fn open(context: &Context) -> Result<async_nats::jetstream::stream::Stream, Error> {
    let stream = context.get_stream(STREAM).await.map_err(|_| Error::History)?;
    let config = &stream.cached_info().config;
    require_protected_history(config).map_err(|_| Error::History)?;
    if config.name != STREAM
        || config.subjects != [format!("{PREFIX}.*.*")]
        || config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || config.republish.is_some()
    {
        return Err(Error::History);
    }
    Ok(stream)
}

async fn check(context: &Context, tenant: &TenantAccount, reference: &str, entry: &str) -> Result<bool, Error> {
    let stream = open(context).await?;
    let subject = format!("{PREFIX}.{tenant}.{reference}");
    let record = match stream.get_last_raw_message_by_subject(&subject).await {
        Ok(record) => record,
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => return Ok(false),
        Err(_) => return Err(Error::History),
    };
    if record.subject.as_str() != subject || record.payload.len() > 4096 {
        return Err(Error::Occupied);
    }
    let expected: Entry = serde_json::from_str(entry).map_err(|_| Error::Plan)?;
    let found: Entry = serde_json::from_slice(&record.payload).map_err(|_| Error::Occupied)?;
    if found != expected {
        return Err(Error::Occupied);
    }
    Ok(true)
}

pub(super) async fn preflight(
    context: &Context,
    tenant: &TenantAccount,
    reference: &str,
    entry: &str,
) -> Result<bool, Error> {
    if entry.len() > 4096
        || reference.len() != 43
        || !reference
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::Plan);
    }
    check(context, tenant, reference, entry).await
}

pub(super) async fn publish(
    context: &Context,
    tenant: &TenantAccount,
    reference: &str,
    entry: &str,
    confirm: impl Future<Output = Result<(), Error>> + Send,
) -> Result<(), Error> {
    let published = check(context, tenant, reference, entry).await?;
    confirm.await?;
    if published {
        return Ok(());
    }
    let subject = format!("{PREFIX}.{tenant}.{reference}");
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(NATS_EXPECTED_STREAM, STREAM);
    headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
    if let Ok(ack) = context
        .publish_with_headers(subject, headers, entry.to_owned().into())
        .await
        && ack.await.is_ok()
    {
        return Ok(());
    }
    if check(context, tenant, reference, entry).await? {
        return Ok(());
    }
    Err(Error::Unconfirmed)
}
