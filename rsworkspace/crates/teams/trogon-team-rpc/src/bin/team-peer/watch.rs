//! Opt-in roster watch. Emits complete snapshots as JSON lines while the
//! connector stays attached. Observations are not grants and never include
//! Session identifiers or message bodies.
use self::constants::{HEARTBEAT, MAX_PEERS, POLL};
use super::discover::{availability, delivery};
use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use std::io::Write;
use std::num::NonZeroU32;
use tokio::time::{MissedTickBehavior, interval, sleep};
use trogon_peer::{PeerDisplayName, PeerId};
use trogon_peer_nats::PeerRpcClient;
use trogon_peer_service::WorkLimit;
use trogonai_proto::convert::datetime_from_timestamp;
use trogonai_proto::peers::v1alpha1::{
    AttachmentRef, DeliveryCapability, HeartbeatRequest, PeerAvailability, PeerCondition, PeerPresence, RosterRequest,
    RosterResponse,
};

mod constants;

type Roster = BTreeMap<String, (PeerRow, DateTime<Utc>)>;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
struct PeerRow {
    peer_id: String,
    display_name: String,
    availability: &'static str,
    condition: Option<&'static str>,
    delivery_capability: &'static str,
}

#[derive(serde::Serialize)]
struct Snapshot<'a> {
    state: &'static str,
    peers: &'a [PeerRow],
}

fn snapshot(peers: &[PeerRow]) -> Snapshot<'_> {
    Snapshot { state: "ok", peers }
}

fn unavailable() -> Snapshot<'static> {
    Snapshot {
        state: "unavailable",
        peers: &[],
    }
}

fn condition(peer: &PeerPresence) -> Result<Option<&'static str>> {
    match peer.condition.as_ref() {
        None => Ok(None),
        Some(value) => match value.as_known() {
            Some(PeerCondition::PEER_CONDITION_RATE_LIMIT) => Ok(Some("rate_limit")),
            Some(PeerCondition::PEER_CONDITION_AUTHENTICATION) => Ok(Some("authentication")),
            Some(PeerCondition::PEER_CONDITION_BUDGET) => Ok(Some("budget")),
            Some(PeerCondition::PEER_CONDITION_APPROVAL) => Ok(Some("approval")),
            Some(PeerCondition::PEER_CONDITION_INPUT) => Ok(Some("input")),
            Some(PeerCondition::PEER_CONDITION_FAILED) => Ok(Some("failed")),
            Some(PeerCondition::PEER_CONDITION_UNSPECIFIED) | None => Err(anyhow!("peer condition missing")),
        },
    }
}

fn presence(peer: PeerPresence, now: DateTime<Utc>) -> Result<Option<(PeerRow, DateTime<Utc>)>> {
    let id = PeerId::parse(peer.peer_id.as_deref().ok_or_else(|| anyhow!("missing peer ID"))?)?;
    let name = PeerDisplayName::new(
        peer.display_name
            .as_deref()
            .ok_or_else(|| anyhow!("missing display name"))?,
    )?;
    let observed = peer
        .observed_at
        .as_option()
        .ok_or_else(|| anyhow!("missing observed time"))?;
    let expires = peer.expires_at.as_option().ok_or_else(|| anyhow!("missing expiry"))?;
    let observed_at = datetime_from_timestamp(observed).map_err(|_| anyhow!("invalid observed time"))?;
    let expires_at = datetime_from_timestamp(expires).map_err(|_| anyhow!("invalid expiry"))?;
    if expires_at <= observed_at {
        return Err(anyhow!("invalid peer lease window"));
    }
    if now >= expires_at {
        return Ok(None);
    }
    Ok(Some((
        PeerRow {
            peer_id: id.as_str().to_owned(),
            display_name: name.as_str().to_owned(),
            availability: availability(&peer)?,
            condition: condition(&peer)?,
            delivery_capability: delivery(&peer)?,
        },
        expires_at,
    )))
}

type Page = (Vec<(PeerRow, DateTime<Utc>)>, Option<String>);

/// Project one roster page into comparable rows and lease deadlines.
/// `observed_at` and renewed deadlines never appear in the emitted document.
fn project_page(response: RosterResponse, now: DateTime<Utc>) -> Result<Page> {
    let mut peers = Vec::with_capacity(response.peers.len());
    for peer in response.peers {
        if let Some(entry) = presence(peer, now)? {
            peers.push(entry);
        }
    }
    let token = response
        .next_page_token
        .filter(|value| !value.is_empty())
        .map(PeerId::parse)
        .transpose()?
        .map(|id| id.to_string());
    Ok((peers, token))
}

fn current(roster: &mut Roster, now: DateTime<Utc>) -> Vec<PeerRow> {
    roster.retain(|_, (_, expiry)| *expiry > now);
    roster.values().map(|(peer, _)| peer.clone()).collect()
}

fn emit(document: Snapshot<'_>, output: &mut impl Write) -> Result<()> {
    serde_json::to_writer(&mut *output, &document)?;
    writeln!(output)?;
    output.flush()?;
    Ok(())
}

async fn fetch_roster(rpc: &PeerRpcClient, reference: &AttachmentRef, page_size: Option<u32>) -> Result<Roster> {
    let mut roster = Roster::new();
    let mut page_token = None;
    for _ in 0..=MAX_PEERS {
        let response = rpc
            .roster(&RosterRequest {
                attachment_ref: reference.clone().into(),
                page_size,
                page_token: page_token.clone(),
            })
            .await
            .map_err(|_| anyhow!("roster unavailable"))?;
        let (page, next) = project_page(response, Utc::now())?;
        for (row, expiry) in page {
            if reference.peer_id.as_deref() == Some(row.peer_id.as_str()) {
                continue;
            }
            if roster.insert(row.peer_id.clone(), (row, expiry)).is_some() || roster.len() > MAX_PEERS {
                return Err(anyhow!("invalid roster page"));
            }
        }
        let Some(token) = next else { return Ok(roster) };
        if page_token.as_ref().is_some_and(|prior| prior >= &token) {
            return Err(anyhow!("roster page did not advance"));
        }
        page_token = Some(token);
    }
    Err(anyhow!("roster exceeded page bound"))
}

pub(super) async fn heartbeat(rpc: &PeerRpcClient, reference: &AttachmentRef) -> Result<()> {
    rpc.heartbeat(&HeartbeatRequest {
        attachment_ref: reference.clone().into(),
        availability: Some(PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(DeliveryCapability::DELIVERY_CAPABILITY_ON_USER_PROMPT.into()),
        ..Default::default()
    })
    .await
    .map_err(|_| anyhow!("managed lease lost"))?;
    Ok(())
}

async fn maintain_lease(rpc: &PeerRpcClient, reference: &AttachmentRef) -> Result<()> {
    let mut ticks = interval(HEARTBEAT);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        heartbeat(rpc, reference).await?;
    }
}

async fn observe(
    rpc: &PeerRpcClient,
    reference: &AttachmentRef,
    page_size: Option<u32>,
    max_snapshots: Option<NonZeroU32>,
    output: &mut impl Write,
) -> Result<()> {
    let mut polls = interval(POLL);
    polls.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut roster = Roster::new();
    let mut previous = None;
    let mut emitted = 0u32;
    loop {
        // Keep the in-flight scan alive while local leases expire. Never
        // publish a partial scan or let a slow page starve the heartbeat.
        let scan = async {
            polls.tick().await;
            fetch_roster(rpc, reference, page_size).await
        };
        tokio::pin!(scan);
        loop {
            let deadline = roster.values().map(|(_, expiry)| *expiry).min();
            let elapsed = async {
                if let Some(at) = deadline {
                    sleep((at - Utc::now()).to_std().unwrap_or_default()).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            let complete = tokio::select! {
                result = &mut scan => { roster = result?; true },
                () = elapsed => false,
            };
            let peers = current(&mut roster, Utc::now());
            if previous.as_ref() != Some(&peers) {
                emit(snapshot(&peers), output)?;
                previous = Some(peers);
                emitted = emitted.saturating_add(1);
                if max_snapshots.is_some_and(|limit| emitted >= limit.get()) {
                    return Ok(());
                }
            }
            if complete {
                break;
            }
        }
    }
}

pub(super) async fn watch(
    rpc: &PeerRpcClient,
    reference: &AttachmentRef,
    page_size: Option<u32>,
    max_snapshots: Option<NonZeroU32>,
    mut output: impl Write,
) -> Result<()> {
    if let Some(size) = page_size {
        WorkLimit::new(size as usize).map_err(|_| anyhow!("invalid page size"))?;
    }
    let result = tokio::select! {
        lease = maintain_lease(rpc, reference) => lease,
        snapshots = observe(rpc,reference,page_size,max_snapshots,&mut output) => snapshots,
    };
    if result.is_err() {
        emit(unavailable(), &mut output)?;
    }
    result
}

#[cfg(test)]
mod tests;
