use std::collections::BTreeSet;

use anyhow::Result;
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::issue::IssueError;
use board_domain::issue_relationships::{
    IssueGraph, RelationshipCommand, RelationshipEvent, RelationshipEventCase, v1 as relationship_v1,
};
use trogon_decider::{EventData, EventDecode, EventEncode, EventType, Evolve};
use trogon_decider_nats::TROGON_EVENT_TYPE;

use super::Transfer;
use crate::Store;
use crate::relationship_graph::Guarded;
use crate::relationship_scope::{IssueRef, map_references};

#[derive(Default)]
struct TransferEdges {
    parent: Option<String>,
    parent_after: Vec<String>,
    children: Vec<String>,
    blocked_by: BTreeSet<String>,
    blocks: BTreeSet<String>,
    related: BTreeSet<String>,
}

impl TransferEdges {
    fn from_graph(graph: &IssueGraph, source: &str, destination: &str) -> Self {
        let mut edges = Self::default();
        for id in [source, destination] {
            let relationships = graph.relationships(id);
            if edges.parent.is_none()
                && let Some(parent) = relationships.parent
            {
                if let Some(index) = graph
                    .relationships(&parent)
                    .children
                    .iter()
                    .position(|sibling| sibling == id)
                {
                    edges.parent_after = graph.relationships(&parent).children[index + 1..].to_vec();
                }
                edges.parent = Some(parent);
            }
            for child in relationships.children {
                push_unique(&mut edges.children, child);
            }
            edges.blocked_by.extend(relationships.blocked_by);
            edges.blocks.extend(relationships.blocks);
            edges.related.extend(relationships.related);
        }
        if edges
            .parent
            .as_deref()
            .is_some_and(|id| id == source || id == destination)
        {
            edges.parent = None;
        }
        edges.children.retain(|id| id != source && id != destination);
        edges.blocked_by.retain(|id| id != source && id != destination);
        edges.blocks.retain(|id| id != source && id != destination);
        edges.related.retain(|id| id != source && id != destination);
        edges
    }
}

fn push_unique(ids: &mut Vec<String>, id: String) {
    if !ids.contains(&id) {
        ids.push(id);
    }
}

fn relationship_event(case: RelationshipEventCase) -> RelationshipEvent {
    RelationshipEvent { event: Some(case) }
}

fn relocated(previous: &str, current: &str) -> RelationshipEvent {
    relationship_event(RelationshipEventCase::Relocated(Box::new(relationship_v1::Relocated {
        previous: previous.to_owned(),
        current: current.to_owned(),
    })))
}

fn child_placed(
    child: String,
    parent: String,
    before: Option<String>,
    previous_parent: Option<String>,
) -> RelationshipEvent {
    relationship_event(RelationshipEventCase::ChildPlaced(Box::new(
        relationship_v1::ChildPlaced {
            child,
            parent,
            before,
            previous_parent,
        },
    )))
}

fn child_removed(child: String, parent: String) -> RelationshipEvent {
    relationship_event(RelationshipEventCase::ChildRemoved(Box::new(
        relationship_v1::ChildRemoved { child, parent },
    )))
}

fn dependency_removed(blocked: String, blocker: String) -> RelationshipEvent {
    relationship_event(RelationshipEventCase::DependencyRemoved(Box::new(
        relationship_v1::DependencyRemoved { blocked, blocker },
    )))
}

fn related_removed(issue: String, other: String) -> RelationshipEvent {
    relationship_event(RelationshipEventCase::RelatedRemoved(Box::new(
        relationship_v1::RelatedRemoved { issue, other },
    )))
}

fn next_reconcile_edge(
    graph: &IssueGraph,
    issue: &str,
    source: &TransferEdges,
    baseline: Option<&TransferEdges>,
) -> Result<Option<RelationshipEvent>> {
    let empty = TransferEdges::default();
    let has_baseline = baseline.is_some();
    let baseline = baseline.unwrap_or(&empty);
    let current = graph.relationships(issue);
    if source.parent != baseline.parent && current.parent != source.parent {
        let event = match &source.parent {
            Some(parent) => {
                let siblings = graph.relationships(parent).children;
                let before = source
                    .parent_after
                    .iter()
                    .find(|sibling| siblings.contains(*sibling))
                    .cloned();
                child_placed(issue.to_owned(), parent.clone(), before, current.parent.clone())
            }
            None => child_removed(issue.to_owned(), current.parent.clone().unwrap_or_default()),
        };
        graph.clone().evolve(&event)?;
        return Ok(Some(event));
    }
    for child in &current.children {
        if baseline.children.contains(child) && !source.children.contains(child) {
            let event = child_removed(child.clone(), issue.to_owned());
            graph.clone().evolve(&event)?;
            return Ok(Some(event));
        }
    }
    if let Some(event) = next_child_reconciliation(graph, issue, source, baseline, has_baseline, &current.children)? {
        return Ok(Some(event));
    }
    for blocker in &current.blocked_by {
        if baseline.blocked_by.contains(blocker) && !source.blocked_by.contains(blocker) {
            let event = dependency_removed(issue.to_owned(), blocker.clone());
            graph.clone().evolve(&event)?;
            return Ok(Some(event));
        }
    }
    for blocker in &source.blocked_by {
        if !baseline.blocked_by.contains(blocker) && !current.blocked_by.contains(blocker) {
            let event = relationship_event(RelationshipEventCase::DependencyAdded(Box::new(
                relationship_v1::DependencyAdded {
                    blocked: issue.to_owned(),
                    blocker: blocker.clone(),
                },
            )));
            graph.clone().evolve(&event)?;
            return Ok(Some(event));
        }
    }
    for blocked in &current.blocks {
        if baseline.blocks.contains(blocked) && !source.blocks.contains(blocked) {
            let event = dependency_removed(blocked.clone(), issue.to_owned());
            graph.clone().evolve(&event)?;
            return Ok(Some(event));
        }
    }
    for blocked in &source.blocks {
        if !baseline.blocks.contains(blocked) && !current.blocks.contains(blocked) {
            let event = relationship_event(RelationshipEventCase::DependencyAdded(Box::new(
                relationship_v1::DependencyAdded {
                    blocked: blocked.clone(),
                    blocker: issue.to_owned(),
                },
            )));
            graph.clone().evolve(&event)?;
            return Ok(Some(event));
        }
    }
    for other in &current.related {
        if baseline.related.contains(other) && !source.related.contains(other) {
            let event = related_removed(issue.to_owned(), other.clone());
            graph.clone().evolve(&event)?;
            return Ok(Some(event));
        }
    }
    for other in &source.related {
        if !baseline.related.contains(other) && !current.related.contains(other) {
            let event = relationship_event(RelationshipEventCase::RelatedAdded(Box::new(
                relationship_v1::RelatedAdded {
                    issue: issue.to_owned(),
                    other: other.clone(),
                },
            )));
            graph.clone().evolve(&event)?;
            return Ok(Some(event));
        }
    }
    Ok(None)
}

fn next_child_reconciliation(
    graph: &IssueGraph,
    issue: &str,
    source: &TransferEdges,
    baseline: &TransferEdges,
    has_baseline: bool,
    current_children: &[String],
) -> Result<Option<RelationshipEvent>> {
    if !has_baseline {
        return next_child_placement(graph, issue, &source.children, current_children);
    }
    let baseline_set: BTreeSet<&str> = baseline.children.iter().map(String::as_str).collect();
    let source_set: BTreeSet<&str> = source.children.iter().map(String::as_str).collect();
    let destination_set: BTreeSet<&str> = current_children.iter().map(String::as_str).collect();
    let source_present: Vec<String> = source
        .children
        .iter()
        .filter(|child| !baseline_set.contains(child.as_str()) || destination_set.contains(child.as_str()))
        .cloned()
        .collect();
    let baseline_common: Vec<&String> = baseline
        .children
        .iter()
        .filter(|child| source_set.contains(child.as_str()))
        .collect();
    let source_common: Vec<&String> = source
        .children
        .iter()
        .filter(|child| baseline_set.contains(child.as_str()))
        .collect();
    if baseline_common != source_common {
        return next_child_placement(graph, issue, &source_present, current_children);
    }
    let Some(index) = (0..source_present.len())
        .rev()
        .find(|index| !destination_set.contains(source_present[*index].as_str()))
    else {
        return Ok(None);
    };
    let child = source_present[index].clone();
    let before = source_present[index + 1..]
        .iter()
        .find(|sibling| destination_set.contains(sibling.as_str()))
        .cloned();
    let event = child_placed(
        child.clone(),
        issue.to_owned(),
        before,
        graph.parent(&child).map(str::to_owned),
    );
    graph.clone().evolve(&event)?;
    Ok(Some(event))
}

fn next_child_placement(
    graph: &IssueGraph,
    issue: &str,
    desired: &[String],
    current_children: &[String],
) -> Result<Option<RelationshipEvent>> {
    if desired.is_empty() {
        return Ok(None);
    }
    let desired_present: Vec<&String> = desired
        .iter()
        .filter(|child| current_children.contains(child))
        .collect();
    let current: Vec<&String> = current_children
        .iter()
        .filter(|child| desired.contains(child))
        .collect();
    let missing = desired.iter().rposition(|child| !current_children.contains(child));
    let index = match missing {
        Some(index) => index,
        None if current != desired_present => (0..desired.len())
            .rev()
            .find(|index| current.get(*index) != desired_present.get(*index))
            .unwrap_or(0),
        None => return Ok(None),
    };
    let child = desired[index].clone();
    let before = desired.get(index + 1).cloned();
    let event = child_placed(
        child.clone(),
        issue.to_owned(),
        before,
        graph.parent(&child).map(str::to_owned),
    );
    graph.clone().evolve(&event)?;
    Ok(Some(event))
}

async fn append_relationship(store: &Store, board: &str, actor: &str, event: &RelationshipEvent) -> Result<()> {
    for _ in 0..10 {
        let head = store.stream().get_info().await?.state.last_sequence;
        if store
            .append_board_event_at(
                head,
                format!("trogonai.board.v1.events.{board}.issue_relationships.relationships"),
                event.event_type()?,
                actor,
                EventEncode::encode(event)?,
            )
            .await?
        {
            return Ok(());
        }
    }
    Err(IssueError::RevisionConflict.into())
}

/// Captures the issue's edges and records its departure, guarded by the relationship cursor
/// the edges were read at.
///
/// An edit that passed its checks before the transfer lock can still land after it. Fencing the
/// departure on the capture cursor makes such an edit either land first, so the capture sees it,
/// or conflict, so it regathers and finds the issue locked. The edges never miss it.
async fn relocate_source(
    source: &Store,
    board: &str,
    actor: &str,
    source_issue: &str,
    destination_issue: &str,
) -> Result<TransferEdges> {
    let command = RelationshipCommand {
        event: relocated(source_issue, destination_issue),
    };
    for _ in 0..10 {
        let (cursor, edges) = capture(source, source_issue, destination_issue).await?;
        match source.commit_relationship_at(board, actor, &command, cursor).await? {
            Guarded::Committed => return Ok(edges),
            Guarded::Moved => {}
            Guarded::Rejected(error) => return Err(error.into()),
        }
    }
    Err(IssueError::RevisionConflict.into())
}

/// Reads the issue's edges with the relationship cursor they were read at.
async fn capture(source: &Store, source_issue: &str, destination_issue: &str) -> Result<(u64, TransferEdges)> {
    let head = source.stream().get_info().await?.state.last_sequence;
    let (cursor, graph) = source.tenant_graph_at(head).await?;
    Ok((
        cursor,
        TransferEdges::from_graph(&graph, source_issue, destination_issue),
    ))
}

async fn previous_copy(destination: &Store, board: &str, id: &str) -> Result<Option<(String, TransferEdges)>> {
    let subject = format!("trogonai.board.v1.events.{board}.issue_relationships.relationships");
    let mut sequence = 1;
    let mut departure = None;
    loop {
        let message = match destination
            .stream()
            .get_first_raw_message_by_subject(&subject, sequence)
            .await
        {
            Ok(message) => message,
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
            Err(error) => return Err(error.into()),
        };
        sequence = message.sequence + 1;
        let kind = message
            .headers
            .get(TROGON_EVENT_TYPE)
            .map(|value| value.as_str())
            .unwrap_or_default();
        let Some(event) = RelationshipEvent::decode(EventData::new(kind, &message.payload))?.into_decoded() else {
            continue;
        };
        let Some(RelationshipEventCase::Relocated(relocated)) = event.event else {
            continue;
        };
        let previous = IssueRef::parse(board, &relocated.previous)?;
        let current = IssueRef::parse(board, &relocated.current)?;
        if previous.board == board && current.board != board && previous.id == id && current.id == id {
            departure = Some((message.sequence, relocated.current));
        }
    }
    let Some((sequence, coordinate)) = departure else {
        return Ok(None);
    };
    let graph = destination.tenant_graph(sequence).await?;
    let edges = TransferEdges::from_graph(&graph, &coordinate, &coordinate);
    Ok(Some((coordinate, edges)))
}

async fn copy_transfer_edges(
    target: &Store,
    destination: &str,
    actor: &str,
    issue: &str,
    source: &TransferEdges,
    baseline: Option<&TransferEdges>,
) -> Result<()> {
    for _ in 0..256 {
        let head = target.stream().get_info().await?.state.last_sequence;
        let graph = target.tenant_graph(head).await?;
        let Some(mut event) = next_reconcile_edge(&graph, issue, source, baseline)? else {
            return Ok(());
        };
        map_references(&mut event, |id| {
            Ok(IssueRef::parse(destination, id)?.relative(destination))
        })?;
        if target
            .append_board_event_at(
                head,
                format!("trogonai.board.v1.events.{destination}.issue_relationships.relationships"),
                event.event_type()?,
                actor,
                EventEncode::encode(&event)?,
            )
            .await?
        {
            continue;
        }
    }
    Err(IssueError::RevisionConflict.into())
}

pub(super) async fn relocate(source: &Store, target: &Store, transfer: &Transfer) -> Result<()> {
    let board = transfer.receipt.source.board.as_str();
    let id = &transfer.receipt.source.id;
    let destination = &transfer.receipt.destination.board;
    let source_issue = format!("{board}/{id}");
    let destination_issue = format!("{destination}/{id}");
    let baseline = Box::pin(previous_copy(target, destination, id)).await?;
    let edges = Box::pin(relocate_source(
        source,
        board,
        &transfer.actor,
        &source_issue,
        &destination_issue,
    ))
    .await?;
    append_relationship(
        target,
        destination,
        &transfer.actor,
        &relocated(&source_issue, &destination_issue),
    )
    .await?;
    if let Some((coordinate, _)) = &baseline
        && coordinate != &source_issue
        && coordinate != &destination_issue
    {
        append_relationship(
            target,
            destination,
            &transfer.actor,
            &relocated(coordinate, &destination_issue),
        )
        .await?;
    }
    Box::pin(copy_transfer_edges(
        target,
        destination,
        &transfer.actor,
        &destination_issue,
        &edges,
        baseline.as_ref().map(|(_, edges)| edges),
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod fence_tests;
#[cfg(test)]
mod tests;
