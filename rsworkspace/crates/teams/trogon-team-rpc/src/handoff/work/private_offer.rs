use buffa::Message;
use trogon_team::{CallerId, PrivateRecipient, WorkError};
use trogon_team_nats::{WorkApi, WorkDispatchError, WorkJetStreamStore};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::{convert::datetime_from_timestamp, teams::OfferPrivateWorkRequest};

use super::super::{Host, opaque};
use super::{Action, Context, Request, dispatch_request, rejected};

pub(in crate::handoff) async fn offer_private(
    host: &Host,
    api: &WorkApi<WorkJetStreamStore>,
    context: &Context,
    body: &[u8],
    automatic_offers: bool,
) -> Result<Vec<u8>, Error> {
    if context.agent_eligibility().is_some() {
        return Err(Error::Denied);
    }
    let private = OfferPrivateWorkRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
    let expected = private
        .recipient_agent_id
        .filter(|agent| opaque(agent))
        .ok_or(Error::InvalidInput)?;
    let offer = private.offer.into_option().ok_or(Error::InvalidInput)?;
    let mut request = Request::offer(offer, context.scope())?;
    let Action::Offer(terms) = &mut request.action else {
        return Err(Error::InvalidInput);
    };
    let _gate = host.preparation.write().await;
    // An earlier offer may have committed before its reply was lost. Keep
    // the original binding even after delivery, cancellation or disconnect.
    let recipient = match api.get(&request.stream).await {
        Ok(view) => view.snapshot.private_recipient.ok_or(Error::Conflict)?,
        Err(WorkDispatchError::Decide(WorkError::MissingWork)) => {
            if automatic_offers
                && super::has_offer(
                    api,
                    &host.project.value,
                    &context.scope().team_id,
                    &terms.correlation_id,
                )
                .await?
            {
                return Err(Error::Conflict);
            }
            resolve(host, &context.scope().team_id, &terms.correlation_id).await?
        }
        Err(other) => return Err(rejected(other)),
    };
    if recipient.caller().as_str() != expected {
        return Err(Error::Denied);
    }
    terms.recipient = Some(recipient);
    dispatch_request(api, context, "OfferPrivateWork", request).await
}

// Resolve exactly one current direct exchange from the complete Team history.
// Neither an Agent supplied by the browser nor the latest activity page proves
// which managed Session owns this request.
async fn resolve(host: &Host, team: &str, id: &str) -> Result<PrivateRecipient, Error> {
    let directory = host.directory(Some(team)).await?;
    let mut found = None;
    for sender in &directory.0 {
        for entry in &sender.history.state().outbox {
            let message = entry.message.as_option().ok_or(Error::InvalidHistory)?;
            if message.message_id.as_deref() != Some(id) {
                continue;
            }
            if found.is_some() || message.reply_to_message_id.is_some() {
                return Err(Error::Conflict);
            }
            found = Some((sender, message));
        }
    }
    let (sender, message) = found.ok_or(Error::NotFound)?;
    let target = directory
        .target(message.recipient_peer_id.as_deref().ok_or(Error::InvalidHistory)?)
        .ok_or(Error::Denied)?;
    if !host.direct_allowed(&sender.binding, &target.binding).await? {
        return Err(Error::Denied);
    }
    let control = host
        .controls
        .read(&host.project.value, team, id)
        .await
        .map_err(|_| Error::Unavailable)?;
    let expires = datetime_from_timestamp(message.expires_at.as_option().ok_or(Error::InvalidHistory)?)
        .map_err(|_| Error::InvalidHistory)?;
    if expires <= chrono::Utc::now()
        || !matches!(control.status.as_str(), "active" | "paused")
        || !matches!(target.delivery_status(id), "accepted" | "queued" | "prepared")
    {
        return Err(Error::Conflict);
    }
    PrivateRecipient::new(
        CallerId::new(&target.binding.agent).map_err(|_| Error::InvalidHistory)?,
        target.id().as_str().to_owned(),
        target.binding.revision,
    )
    .map_err(|_| Error::InvalidHistory)
}
