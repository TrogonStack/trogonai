//! Show only live roster entries. An absent Peer may be offline or outside the caller's scope.
use anyhow::{Result, anyhow};
use serde_json::{Map, Value};
use trogon_peer::{PeerDisplayName, PeerId};
use trogon_peer_nats::PeerRpcClient;
use trogon_peer_service::WorkLimit;
use trogonai_proto::peers::v1alpha1::{
    AttachmentRef, DeliveryCapability, PeerAvailability, PeerPresence, RosterRequest, RosterResponse,
};

pub(super) fn availability(peer: &PeerPresence) -> Result<&'static str> {
    match peer.availability.and_then(|value| value.as_known()) {
        Some(PeerAvailability::PEER_AVAILABILITY_READY) => Ok("ready"),
        Some(PeerAvailability::PEER_AVAILABILITY_BUSY) => Ok("busy"),
        Some(PeerAvailability::PEER_AVAILABILITY_BLOCKED) => Ok("blocked"),
        Some(PeerAvailability::PEER_AVAILABILITY_DRAINING) => Ok("draining"),
        _ => Err(anyhow!("peer availability missing")),
    }
}

pub(super) fn delivery(peer: &PeerPresence) -> Result<&'static str> {
    match peer.delivery_capability.map(|value| value.as_known()) {
        None | Some(Some(DeliveryCapability::DELIVERY_CAPABILITY_ON_USER_PROMPT)) => Ok("on_user_prompt"),
        Some(Some(DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE)) => Ok("autonomous_idle_wake"),
        Some(Some(DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER)) => Ok("private_role_worker"),
        _ => Err(anyhow!("unknown peer delivery capability")),
    }
}

fn presence(peer: PeerPresence) -> Result<Value> {
    let availability = availability(&peer)?;
    let delivery = delivery(&peer)?;
    let id = PeerId::parse(peer.peer_id.ok_or_else(|| anyhow!("missing peer ID"))?)?;
    let name = PeerDisplayName::new(peer.display_name.ok_or_else(|| anyhow!("missing display name"))?)?;
    let mut row = Map::new();
    row.insert("delivery_capability".into(), delivery.into());
    row.insert("peer_id".into(), id.as_str().into());
    row.insert("display_name".into(), name.as_str().into());
    row.insert("availability".into(), availability.into());
    Ok(Value::Object(row))
}

pub(super) fn project(response: RosterResponse) -> Result<Value> {
    let peers = response.peers.into_iter().map(presence).collect::<Result<Vec<_>>>()?;
    let token = response
        .next_page_token
        .filter(|s| !s.is_empty())
        .map(PeerId::parse)
        .transpose()?;
    let mut result = Map::new();
    result.insert("peers".into(), Value::Array(peers));
    result.insert("next_page_token".into(), token.map(|id| id.to_string()).into());
    Ok(Value::Object(result))
}

pub(super) async fn discover(
    rpc: &PeerRpcClient,
    reference: &AttachmentRef,
    page_size: Option<u32>,
    page_token: Option<String>,
) -> Result<Value> {
    if let Some(size) = page_size {
        WorkLimit::new(size as usize).map_err(|_| anyhow!("invalid page size"))?;
    }
    let token = page_token.map(PeerId::parse).transpose()?;
    let response = rpc
        .roster(&RosterRequest {
            attachment_ref: reference.clone().into(),
            page_size,
            page_token: token.map(|id| id.to_string()),
        })
        .await
        .map_err(|_| anyhow!("roster unavailable"))?;
    project(response)
}
