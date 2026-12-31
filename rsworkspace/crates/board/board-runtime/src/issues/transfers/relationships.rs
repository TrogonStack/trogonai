use std::collections::BTreeSet;

use anyhow::Result;
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::issue_book::TransferId;
use board_domain::issue_relationships::{GRAPH_ID, TransferGraphCommand, TransferGraphError};
use board_domain::issue_relationships::{IssueGraph, RelationshipEvent, RelationshipEventCase, v1 as relationship_v1};
use board_domain::transfer_process::RecordTransferProgress;
use buffa::Message;
use sha2::{Digest, Sha256};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogon_decider::{EventData, EventDecode, Evolve};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_runtime::{CommandError, ConflictRetryLimit, DecisionError, Headers};
use trogonai_board_issues_proto::v1::{
    TransferProcessEvent, TransferRelationshipIntent, transfer_relationship_intent as intent,
};

use super::Transfer;
use crate::Store;
use crate::relationship_scope::IssueRef;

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
        previous_issue_id: previous.to_owned(),
        current_issue_id: current.to_owned(),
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
            child_issue_id: child,
            parent_issue_id: parent,
            before_issue_id: before,
            previous_parent_issue_id: previous_parent,
        },
    )))
}

fn child_removed(child: String, parent: String) -> RelationshipEvent {
    relationship_event(RelationshipEventCase::ChildRemoved(Box::new(
        relationship_v1::ChildRemoved {
            child_issue_id: child,
            parent_issue_id: parent,
        },
    )))
}

fn dependency_removed(blocked: String, blocker: String) -> RelationshipEvent {
    relationship_event(RelationshipEventCase::DependencyRemoved(Box::new(
        relationship_v1::DependencyRemoved {
            blocked_issue_id: blocked,
            blocker_issue_id: blocker,
        },
    )))
}

fn related_removed(issue: String, other: String) -> RelationshipEvent {
    relationship_event(RelationshipEventCase::RelatedRemoved(Box::new(
        relationship_v1::RelatedRemoved {
            issue_id: issue,
            other_issue_id: other,
        },
    )))
}

#[cfg(test)]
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
                    blocked_issue_id: issue.to_owned(),
                    blocker_issue_id: blocker.clone(),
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
                    blocked_issue_id: blocked.clone(),
                    blocker_issue_id: issue.to_owned(),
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
                    issue_id: issue.to_owned(),
                    other_issue_id: other.clone(),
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
        let Some(event) = <RelationshipEvent as EventDecode>::decode(EventData::new(kind, &message.payload))? else {
            continue;
        };
        let moves = match &event.event {
            Some(RelationshipEventCase::Relocated(moved)) => vec![moved.as_ref()],
            Some(RelationshipEventCase::TransferDecided(receipt)) => receipt
                .applied
                .iter()
                .filter_map(|e| match &e.event {
                    Some(RelationshipEventCase::Relocated(moved)) => Some(moved.as_ref()),
                    _ => None,
                })
                .collect(),
            _ => continue,
        };
        for relocated in moves {
            let previous = IssueRef::parse(board, &relocated.previous_issue_id)?;
            let current = IssueRef::parse(board, &relocated.current_issue_id)?;
            if previous.board == board && current.board != board && previous.id == id && current.id == id {
                departure = Some((message.sequence, current.qualified()));
            }
        }
    }
    let Some((sequence, coordinate)) = departure else {
        return Ok(None);
    };
    let graph = destination.tenant_graph(sequence).await?;
    let edges = TransferEdges::from_graph(&graph, &coordinate, &coordinate);
    Ok(Some((coordinate, edges)))
}

fn copy_candidates(
    graph: &IssueGraph,
    issue: &str,
    source: &TransferEdges,
    baseline: Option<&TransferEdges>,
) -> Vec<RelationshipEvent> {
    let empty = TransferEdges::default();
    let previous = baseline.unwrap_or(&empty);
    let current = graph.relationships(issue);
    let mut events = Vec::new();
    if source.parent != previous.parent && source.parent != current.parent {
        match &source.parent {
            Some(parent) => {
                let siblings = graph.relationships(parent).children;
                let anchor = source
                    .parent_after
                    .iter()
                    .find(|child| siblings.contains(child))
                    .cloned();
                events.push(child_placed(
                    issue.into(),
                    parent.clone(),
                    anchor,
                    current.parent.clone(),
                ));
            }
            None => {
                if let Some(parent) = current.parent {
                    events.push(child_removed(issue.into(), parent));
                }
            }
        }
    }
    for child in &current.children {
        if previous.children.contains(child) && !source.children.contains(child) {
            events.push(child_removed(child.clone(), issue.into()));
        }
    }
    for (index, child) in source.children.iter().enumerate() {
        if !previous.children.contains(child) && !current.children.contains(child) {
            let before = source.children[index + 1..]
                .iter()
                .find(|sibling| current.children.contains(sibling))
                .cloned();
            events.push(child_placed(
                child.clone(),
                issue.into(),
                before,
                graph.parent(child).map(str::to_owned),
            ));
        }
    }
    for (old, new, present, reverse) in [
        (&previous.blocked_by, &source.blocked_by, &current.blocked_by, false),
        (&previous.blocks, &source.blocks, &current.blocks, true),
    ] {
        for other in old.difference(new).filter(|id| present.contains(id)) {
            let (blocked, blocker) = if reverse {
                (other.as_str(), issue)
            } else {
                (issue, other.as_str())
            };
            events.push(dependency_removed(blocked.into(), blocker.into()));
        }
        for other in new.difference(old).filter(|id| !present.contains(id)) {
            let (blocked, blocker) = if reverse {
                (other.as_str(), issue)
            } else {
                (issue, other.as_str())
            };
            events.push(relationship_event(RelationshipEventCase::DependencyAdded(Box::new(
                relationship_v1::DependencyAdded {
                    blocked_issue_id: blocked.into(),
                    blocker_issue_id: blocker.into(),
                },
            ))));
        }
    }
    for other in previous
        .related
        .difference(&source.related)
        .filter(|id| current.related.contains(id))
    {
        events.push(related_removed(issue.into(), other.clone()));
    }
    for other in source
        .related
        .difference(&previous.related)
        .filter(|id| !current.related.contains(id))
    {
        events.push(relationship_event(RelationshipEventCase::RelatedAdded(Box::new(
            relationship_v1::RelatedAdded {
                issue_id: issue.into(),
                other_issue_id: other.clone(),
            },
        ))));
    }
    events
}

async fn execute_graph_step(
    store: &Store,
    board: &str,
    actor: &str,
    command: &TransferGraphCommand,
) -> Result<relationship_v1::TransferRelationshipDecision> {
    let feed = store.relationship_feed(board);
    match feed
        .command(command)
        .with_headers(Headers::from_entries([("actor", actor)])?)
        .with_conflict_retry(ConflictRetryLimit::try_new(32)?)
        .execute()
        .await
    {
        Ok(result) => match result.events().first().event.as_ref() {
            Some(RelationshipEventCase::TransferDecided(receipt)) => Ok((**receipt).clone()),
            _ => anyhow::bail!("missing transfer graph decision"),
        },
        Err(CommandError::Decision(DecisionError::Rejected(TransferGraphError::Recorded(receipt)))) => Ok(receipt),
        Err(error) => Err(error.into()),
    }
}

impl TransferEdges {
    fn to_proto(&self) -> intent::Edges {
        intent::Edges {
            parent_issue_id: self.parent.clone(),
            parent_after_issue_ids: self.parent_after.clone(),
            child_issue_ids: self.children.clone(),
            blocked_by_issue_ids: self.blocked_by.iter().cloned().collect(),
            blocks_issue_ids: self.blocks.iter().cloned().collect(),
            related_issue_ids: self.related.iter().cloned().collect(),
        }
    }
    fn from_proto(value: &intent::Edges) -> Self {
        Self {
            parent: value.parent_issue_id.clone(),
            parent_after: value.parent_after_issue_ids.clone(),
            children: value.child_issue_ids.clone(),
            blocked_by: value.blocked_by_issue_ids.iter().cloned().collect(),
            blocks: value.blocks_issue_ids.iter().cloned().collect(),
            related: value.related_issue_ids.iter().cloned().collect(),
        }
    }
}

async fn depart_and_capture(
    store: &Store,
    board: &str,
    actor: &str,
    transfer_id: &str,
    prior: &str,
    current: &str,
) -> Result<TransferEdges> {
    let command = TransferGraphCommand {
        transfer_id: transfer_id.into(),
        step: "depart".into(),
        input_digest: Sha256::digest(serde_json::to_vec(&(transfer_id, prior, current))?).to_vec(),
        changes: vec![relocated(prior, current)],
    };
    let feed = store.relationship_feed(board);
    let position = match feed
        .command(&command)
        .with_headers(Headers::from_entries([("actor", actor)])?)
        .with_conflict_retry(ConflictRetryLimit::try_new(32)?)
        .execute()
        .await
    {
        Ok(result) => result.stream_position().as_u64(),
        Err(CommandError::Decision(DecisionError::Rejected(TransferGraphError::Recorded(_)))) => {
            let subject = format!("trogonai.board.v1.events.{board}.issue_relationships.relationships");
            let mut next = 1;
            loop {
                let record = store.stream().get_first_raw_message_by_subject(&subject, next).await?;
                next = record.sequence + 1;
                let kind = record
                    .headers
                    .get(TROGON_EVENT_TYPE)
                    .map(|value| value.as_str())
                    .unwrap_or_default();
                let event = <RelationshipEvent as EventDecode>::decode(EventData::new(kind, &record.payload))?;
                if matches!(event.and_then(|event| event.event), Some(RelationshipEventCase::TransferDecided(receipt)) if receipt.transfer_id == transfer_id && receipt.step == "depart")
                {
                    break record.sequence;
                }
            }
        }
        Err(error) => return Err(error.into()),
    };
    // Replay the graph immediately before the accepted departure, including on crash recovery.
    Ok(TransferEdges::from_graph(
        &store.tenant_graph(position - 1).await?,
        prior,
        current,
    ))
}

pub(super) async fn capture(source: &Store, target: &Store, transfer: &Transfer) -> Result<TransferRelationshipIntent> {
    let board = &transfer.receipt.source.board;
    if let Some(intent) = source
        .transfer_process_state(board, &transfer.id())
        .await?
        .relationship_intent()
    {
        // Older processes persisted their intent before submitting the departure.
        let id = &transfer.receipt.source.id;
        let prior = format!("{board}/{id}");
        let current = format!("{}/{id}", transfer.receipt.destination.board);
        let graph = source
            .tenant_graph(source.stream().get_info().await?.state.last_sequence)
            .await?;
        if !graph
            .transfers
            .iter()
            .any(|r| r.transfer_id == transfer.id().as_str() && r.step == "depart")
        {
            execute_graph_step(
                source,
                board,
                &transfer.actor,
                &TransferGraphCommand {
                    transfer_id: transfer.id().as_str().into(),
                    step: "depart".into(),
                    input_digest: intent.input_digest.clone(),
                    changes: vec![relocated(&prior, &current)],
                },
            )
            .await?;
        }
        return Ok(intent.clone());
    }
    let id = &transfer.receipt.source.id;
    let destination = &transfer.receipt.destination.board;
    let edges = depart_and_capture(
        source,
        board,
        &transfer.actor,
        transfer.id().as_str(),
        &format!("{board}/{id}"),
        &format!("{destination}/{id}"),
    )
    .await?;
    let baseline = previous_copy(target, destination, id).await?;
    let mut input = TransferRelationshipIntent {
        source: edges.to_proto().into(),
        baseline: baseline.as_ref().map(|(_, edges)| edges.to_proto()).into(),
        previous_issue_id: baseline.map(|(id, _)| id),
        input_digest: Vec::new(),
    };
    input.input_digest = Sha256::digest(input.encode_to_vec()).to_vec();
    source
        .record_transfer_progress(
            board,
            &RecordTransferProgress {
                id: transfer.id(),
                event: TransferProcessEvent {
                    event: Some(input.clone().into()),
                },
            },
        )
        .await?;
    Ok(input)
}

pub(super) async fn relocate(source: &Store, target: &Store, transfer: &Transfer) -> Result<()> {
    let board = transfer.receipt.source.board.as_str();
    let destination = transfer.receipt.destination.board.as_str();
    let id = &transfer.receipt.source.id;
    let prior = format!("{board}/{id}");
    let current = format!("{destination}/{id}");
    let intent = capture(source, target, transfer).await?;
    let command = |step: &str, changes: Vec<RelationshipEvent>| TransferGraphCommand {
        transfer_id: transfer.id().as_str().into(),
        step: step.into(),
        input_digest: intent.input_digest.clone(),
        changes,
    };
    let mut relocations = vec![relocated(&prior, &current)];
    if let Some(earlier) = intent.previous_issue_id.as_deref()
        && earlier != prior
        && earlier != current
    {
        relocations.push(relocated(earlier, &current));
    }
    execute_graph_step(target, destination, &transfer.actor, &command("arrive", relocations)).await?;
    let cmd = CopyTransferEdges {
        issue: &current,
        id: transfer.id(),
        intent: &intent,
    };
    let feed = target.relationship_feed(destination);
    let result = match feed
        .command(&cmd)
        .with_headers(Headers::from_entries([("actor", transfer.actor.as_str())])?)
        .with_conflict_retry(ConflictRetryLimit::try_new(32)?)
        .execute()
        .await
    {
        Ok(result) => match result.events().first().event.as_ref() {
            Some(RelationshipEventCase::TransferDecided(receipt)) => (**receipt).clone(),
            _ => anyhow::bail!("missing relationship copy receipt"),
        },
        Err(CommandError::Decision(DecisionError::Rejected(TransferGraphError::Recorded(receipt)))) => receipt,
        Err(error) => return Err(error.into()),
    };
    #[cfg(feature = "test-support")]
    super::test_hook::checkpoint(super::test_hook::CrashAfter::GraphCopy)?;
    for edge in result.quarantined {
        source
            .record_transfer_progress(
                board,
                &RecordTransferProgress {
                    id: transfer.id(),
                    event: TransferProcessEvent {
                        event: Some(edge.into()),
                    },
                },
            )
            .await?;
    }
    Ok(())
}

struct CopyTransferEdges<'a> {
    issue: &'a str,
    id: TransferId,
    intent: &'a TransferRelationshipIntent,
}

impl Decider for CopyTransferEdges<'_> {
    type StreamId = str;
    type State = IssueGraph;
    type Event = RelationshipEvent;
    type DecideError = TransferGraphError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        GRAPH_ID
    }
    fn decide(graph: Active<IssueGraph>, cmd: &Self) -> Result<Decision<Self>, TransferGraphError> {
        let graph = graph.into_state();
        let source = TransferEdges::from_proto(&cmd.intent.source);
        let baseline = cmd.intent.baseline.as_option().map(TransferEdges::from_proto);
        let changes = copy_candidates(graph, cmd.issue, &source, baseline.as_ref());
        let step = TransferGraphCommand {
            transfer_id: cmd.id.as_str().into(),
            step: "copy".into(),
            input_digest: cmd.intent.input_digest.clone(),
            changes,
        };
        let mut receipt = step.receipt(graph)?;
        let mut staged = graph.clone();
        for event in &receipt.applied {
            staged = staged.evolve(event)?;
        }
        let mut desired = source;
        desired.children.retain(|id| staged.parent(id) == Some(cmd.issue));
        let empty = TransferEdges::default();
        let should_reorder = baseline.as_ref().is_none_or(|prior| {
            let left: Vec<_> = prior
                .children
                .iter()
                .filter(|id| desired.children.contains(id))
                .collect();
            let right: Vec<_> = desired
                .children
                .iter()
                .filter(|id| prior.children.contains(id))
                .collect();
            left != right
        });
        if should_reorder {
            while let Some(event) = next_child_reconciliation(
                &staged,
                cmd.issue,
                &desired,
                &empty,
                false,
                &staged.relationships(cmd.issue).children,
            )
            .map_err(|_| TransferGraphError::Conflict)?
            {
                staged = staged.evolve(&event)?;
                receipt.applied.push(event);
            }
        }
        Ok(Decision::event(RelationshipEvent {
            event: Some(receipt.into()),
        }))
    }
}

impl Store {
    pub async fn readable_transfer_quarantines(
        &self,
        callers: &impl crate::relationship_scope::BoardCallers,
        receipt: &super::TransferReceipt,
    ) -> Result<Vec<relationship_v1::TransferEdgeQuarantined>> {
        let source = &receipt.source.board;
        let state = self
            .for_board(source)
            .await?
            .transfer_process_state(source, &receipt.transfer_id)
            .await?;
        let mut visible = Vec::new();
        for edge in state.quarantined_edges() {
            let mut readable = true;
            for coordinate in [&edge.from_issue_id, &edge.to_issue_id]
                .into_iter()
                .chain(&edge.conflicting_path_issue_ids)
            {
                let reference = IssueRef::parse(&receipt.destination.board, coordinate)?;
                let Some(caller) = callers.caller(reference.board).await? else {
                    readable = false;
                    break;
                };
                if self
                    .for_board(reference.board)
                    .await?
                    .readable_issue_id(reference.board, &caller, reference.id)
                    .await
                    .is_err()
                {
                    readable = false;
                    break;
                }
            }
            if readable {
                visible.push(edge.clone());
            }
        }
        Ok(visible)
    }
}
#[cfg(test)]
mod fence_tests;
#[cfg(test)]
mod tests;
