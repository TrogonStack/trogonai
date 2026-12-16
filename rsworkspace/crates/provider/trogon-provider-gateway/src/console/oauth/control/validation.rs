use std::collections::HashSet;

use trogonai_proto::connections::authorization_attempts::v1alpha1::AuthorizationAttemptPhase;
use trogonai_proto::connections::connections::v1alpha1::ConnectionLifecycle;

use super::{
    ConnectionResourceName, ConsentAction, ConsentMutationKey, Control, ControlAction, Error, Started, Url,
    constants::MAX_AUTHORIZATION_URL, now, rpc, types,
};

fn connector(release: &types::ConnectorReleaseRef) -> Option<&types::ConnectorId> {
    release.resource_parent.as_option()?.connector_id.as_option()
}

pub(super) fn settings(project: &str, release: &types::ConnectorReleaseRef, endpoint: &Url) -> Result<(), Error> {
    if project.trim().is_empty()
        || connector(release).is_none_or(|id| id.value.trim().is_empty())
        || release
            .release_id
            .as_option()
            .is_none_or(|id| id.value.trim().is_empty())
        || release
            .definition_digest
            .as_option()
            .is_none_or(|digest| digest.algorithm != "sha256" || digest.value.len() != 32)
        || endpoint.scheme() != "https"
        || !endpoint.has_host()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) fn terminal(status: &rpc::ConnectionStatus) -> bool {
    matches!(
        status.lifecycle.as_known(),
        Some(ConnectionLifecycle::Revoked | ConnectionLifecycle::Aborted)
    )
}

pub(super) fn status(
    status: &rpc::ConnectionStatus,
    resource: &ConnectionResourceName,
    release: &types::ConnectorReleaseRef,
) -> Result<(), Error> {
    let generation_matches = match status.lifecycle.as_known() {
        None | Some(ConnectionLifecycle::Unspecified) => false,
        Some(ConnectionLifecycle::Pending | ConnectionLifecycle::Aborted) => status.authorization_generation.is_none(),
        Some(_) => status.authorization_generation.is_some_and(|n| n > 0),
    };
    if !generation_matches
        || status.stream_revision == 0
        || status.resource.as_option() != Some(resource)
        || status.resource_parent != resource.resource_parent
        || status.connector_id.as_option() != connector(release)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) fn check_receipt(
    receipt: &rpc::ControlRequestRecord,
    action: ControlAction,
    request_id: &str,
    resource: &ConnectionResourceName,
) -> Result<(), Error> {
    if receipt.request_id.as_option().is_none_or(|id| id.value != request_id)
        || receipt.action.as_known() != Some(action)
        || receipt.phase.as_known() != Some(rpc::ControlRequestPhase::Committed)
        || receipt.failure.is_set()
        || receipt.connection.as_option() != Some(resource)
        || receipt.resource_parent != resource.resource_parent
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) fn started(
    control: &Control,
    provider: &super::Provider,
    consent: Option<&rpc::ConsentStart>,
    key: &ConsentMutationKey,
    connection: &types::ConnectionId,
) -> Result<Started, Error> {
    let consent = consent.ok_or(Error::Invalid)?;
    let receipt = consent.receipt.as_option().ok_or(Error::Invalid)?;
    let status = consent.status.as_option().ok_or(Error::Invalid)?;
    let redirect = consent.redirect.as_option().ok_or(Error::Invalid)?;
    let action = match key.action {
        ConsentAction::StartConnect => ControlAction::StartConnect,
        ConsentAction::Reconnect => ControlAction::Reconnect,
        ConsentAction::CancelConnect => return Err(Error::Invalid),
    };
    let resource = ConnectionResourceName {
        resource_parent: control.parent.clone().into(),
        connection_id: connection.clone().into(),
    };
    check_receipt(receipt, action, &key.request_id, &resource)?;
    let attempt = receipt.authorization_attempt.as_option().ok_or(Error::Invalid)?;
    if attempt.attempt_id.as_option() != Some(&key.attempt_id())
        || attempt.resource_parent != resource.resource_parent
        || status.resource != receipt.authorization_attempt
        || status.connection != receipt.connection
        || status.resource_parent != resource.resource_parent
        || status.failure.is_set()
        || status.stream_revision == 0
        || status.phase.as_known() != Some(AuthorizationAttemptPhase::AwaitingConsent)
        || status.expires_at != redirect.expires_at
        || redirect.expires_at.as_option().ok_or(Error::Invalid)?.seconds <= now()?
    {
        return Err(Error::Invalid);
    }
    Ok(Started {
        connection_id: connection.value.clone(),
        authorization_url: authorize_url(&provider.endpoint, &control.callback, &redirect.authorization_url)?,
    })
}

pub(super) fn authorize_url(endpoint: &Url, callback: &str, raw: &str) -> Result<Url, Error> {
    if raw.len() > MAX_AUTHORIZATION_URL || raw.split_once('?').map(|(base, _)| base) != Some(endpoint.as_str()) {
        return Err(Error::Invalid);
    }
    let url = Url::parse(raw).map_err(|_| Error::Invalid)?;
    if url.fragment().is_some() || url.origin() != endpoint.origin() || url.path() != endpoint.path() {
        return Err(Error::Invalid);
    }
    let mut keys = HashSet::new();
    for (name, value) in url.query_pairs() {
        if !keys.insert(name.clone()) || value.is_empty() {
            return Err(Error::Invalid);
        }
        match name.as_ref() {
            "redirect_uri" if value != callback => return Err(Error::Invalid),
            "response_type" if value != "code" => return Err(Error::Invalid),
            "code_challenge_method" if value != "S256" => return Err(Error::Invalid),
            "code_challenge"
                if value.len() != 43
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
            {
                return Err(Error::Invalid);
            }
            "access_token" | "refresh_token" | "client_secret" | "code_verifier" | "code" => {
                return Err(Error::Invalid);
            }
            _ => {}
        }
    }
    if ![
        "response_type",
        "client_id",
        "redirect_uri",
        "state",
        "code_challenge",
        "code_challenge_method",
    ]
    .iter()
    .all(|name| keys.contains(*name))
    {
        return Err(Error::Invalid);
    }
    Ok(url)
}
