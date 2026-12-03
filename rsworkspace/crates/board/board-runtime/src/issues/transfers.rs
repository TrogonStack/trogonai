use super::*;
use crate::batch::Append;
use crate::issue_relationships::BoardCallers;
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{self, stream::RawMessageErrorKind};
use board_domain::issue_catalog::{Catalog, CatalogKind, Definition};

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("this issue is enrolled in the board's worker queue")]
    Enrolled,
    #[error("only open issues can transfer")]
    Closed,
    #[error("this issue has board-local linked execution or review work")]
    LinkedWork,
    #[error("a message identifier already exists on the destination board")]
    MessageConflict,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLocation {
    pub board: String,
    pub id: String,
    pub number: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferReceipt {
    pub source: IssueLocation,
    pub destination: IssueLocation,
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Transfer {
    pub receipt: TransferReceipt,
    pub home: String,
    pub home_number: u64,
    pub channel: ChannelPath,
    actor: String,
    key: String,
    expected: Option<u64>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Transfers {
    aliases: BTreeMap<u64, String>,
    moved: BTreeMap<String, Transfer>,
    receipts: BTreeMap<String, BTreeMap<String, Transfer>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum TransferEvent {
    Suggestion(Box<super::suggestions::TransferredSuggestion>),
    Departed(Transfer),
    Arrived { transfer: Transfer, issue: Box<Issue> },
}

impl TransferEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Suggestion(_) => "issue.suggestion_transferred",
            Self::Departed(_) => "issue.transferred_out",
            Self::Arrived { .. } => "issue.transferred_in",
        }
    }
    pub(super) fn apply(&self, book: &mut Book) {
        match self {
            Self::Suggestion(item) => item.apply(&mut book.suggestions),
            Self::Departed(t) => {
                let source = &t.receipt.source;
                book.suggestions.remove(&source.id);
                book.issues.remove(&source.id);
                book.numbers.remove(&source.number);
                book.transfers.aliases.insert(source.number, source.id.clone());
                book.transfers.moved.insert(source.id.clone(), t.clone());
                book.transfers
                    .receipts
                    .entry(t.actor.clone())
                    .or_default()
                    .insert(t.key.clone(), t.clone());
            }
            Self::Arrived { issue, .. } => {
                book.numbers.insert(issue.number, issue.id.clone());
                book.issues.insert(issue.id.clone(), (**issue).clone());
                book.transfers.moved.remove(&issue.id);
            }
        }
    }
}

impl Book {
    pub(super) fn next_number(&self) -> Result<u64, IssueError> {
        self.numbers
            .keys()
            .next_back()
            .into_iter()
            .chain(self.transfers.aliases.keys().next_back())
            .copied()
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(IssueError::Invalid("issue number overflow"))
    }
    fn alias(&self, input: &str) -> Option<&str> {
        if let Ok(n) = input.trim_start_matches('#').parse::<u64>() {
            self.transfers.aliases.get(&n).map(String::as_str)
        } else {
            self.transfers.moved.get(input).map(|t| t.receipt.source.id.as_str())
        }
    }
}

pub(super) fn metadata(issue: &mut Issue, source: &Catalog, target: &Catalog) -> Result<()> {
    let entry = |catalog: &Catalog, kind: CatalogKind, name: &str| {
        catalog
            .entries
            .values()
            .find(|e| e.definition.kind() == kind && e.name == name)
            .map(|e| e.definition.clone())
    };
    issue
        .data
        .labels
        .retain(|name| entry(target, CatalogKind::Label, name).is_some());
    if let Some(name) = &issue.data.milestone {
        let matched = matches!((entry(source,CatalogKind::Milestone,name),entry(target,CatalogKind::Milestone,name)),
           (Some(Definition::Milestone{due_on:a,..}),Some(Definition::Milestone{due_on:b,..})) if a==b);
        if !matched {
            issue.data.milestone = None;
        }
    }
    if let Some(t) = &issue.data.issue_type
        && target.managed.contains(&CatalogKind::IssueType)
        && entry(target, CatalogKind::IssueType, t).is_none()
    {
        issue.data.issue_type = None;
    }
    if target.managed.contains(&CatalogKind::Field) {
        issue.data.fields.retain(|name, _| {
            entry(source, CatalogKind::Field, name) == entry(target, CatalogKind::Field, name)
                && entry(target, CatalogKind::Field, name).is_some()
        });
    }
    target.validate_issue(&issue.data, None)?;
    Ok(())
}

pub(super) async fn last<T: serde::de::DeserializeOwned>(
    stream: &jetstream::stream::Stream,
    subject: String,
) -> Result<Option<T>> {
    match stream.get_last_raw_message_by_subject(&subject).await {
        Ok(msg) => Ok(Some(serde_json::from_slice(&msg.payload)?)),
        Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(crate) async fn binding(stream: &jetstream::stream::Stream, board: &str, issue: &str) -> Result<Option<Transfer>> {
    let Some(home): Option<String> = last(stream, format!("board.v1.events.{board}.issue_home.{issue}")).await? else {
        return Ok(None);
    };
    let moved: Transfer = last(stream, format!("board.v1.events.{home}.issue_owner.{issue}"))
        .await?
        .context("missing issue transfer owner")?;
    Ok(Some(moved))
}

impl Store {
    pub(crate) async fn issue_storage_home(&self, board: &str, id: &str) -> Result<String> {
        if let Some(t) = binding(self.stream(), board, id).await? {
            ensure!(t.receipt.destination.board == board, IssueError::Missing);
            Ok(t.home)
        } else {
            Ok(board.to_owned())
        }
    }
    pub(crate) async fn logical_issue_board(&self, board: &str, id: &str) -> Result<Option<String>> {
        let route = binding(&self.stream, board, id).await?;
        let home = route.as_ref().map_or(board, |t| t.home.as_str());
        if super::deletion::deleted(&self.stream, home, id).await? {
            return Ok(None);
        }
        Ok(Some(
            route.map_or_else(|| board.to_owned(), |t| t.receipt.destination.board),
        ))
    }
    pub(crate) async fn incoming_transfers(&self, board: &str) -> Result<Vec<Transfer>> {
        let head = self.stream.get_info().await?.state.last_sequence;
        let owners: BTreeMap<String, Transfer> = self
            .tenant_projection(
                head,
                "board.v1.events.*.issue_owner.*",
                "tenant.issue_transfers.v1",
                |mut owners: BTreeMap<String, Transfer>, _, rec| {
                    let t: Transfer = serde_json::from_slice(rec.payload)?;
                    owners.insert(format!("{}/{}", t.home, t.receipt.destination.id), t);
                    Ok(owners)
                },
            )
            .await?;
        Ok(owners
            .into_values()
            .filter(|t| t.receipt.destination.board == board && t.home != board)
            .collect())
    }

    pub async fn resolve_issue_location(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        input: &str,
    ) -> Result<IssueLocation> {
        let who = callers.caller(board).await?.ok_or(IssueError::Missing)?;
        let book = self.issue_book(board).await?;
        if let Ok(issue) = book.get(input) {
            ensure!(
                can_read(&self.board_state(board).await?, &who.access, &issue.data.channel),
                IssueError::Missing
            );
            return Ok(IssueLocation {
                board: board.into(),
                id: issue.id.clone(),
                number: issue.number,
            });
        }
        let id = book.alias(input).ok_or(IssueError::Missing)?;
        let moved = binding(&self.stream, board, id).await?.ok_or(IssueError::Missing)?;
        ensure!(
            can_read(&self.board_state(board).await?, &who.access, &moved.channel),
            IssueError::Missing
        );
        let destination = moved.receipt.destination;
        let who = callers.caller(&destination.board).await?.ok_or(IssueError::Missing)?;
        self.readable_issue_id(&destination.board, &who, &destination.id)
            .await?;
        Ok(destination)
    }

    pub async fn transfer_issue(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        input: &str,
        destination: &str,
        expected: Option<u64>,
        key: &str,
    ) -> Result<TransferReceipt> {
        Box::pin(self.apply_transfer(board, callers, input, destination, expected, key)).await
    }

    async fn apply_transfer(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        input: &str,
        destination: &str,
        expected: Option<u64>,
        key: &str,
    ) -> Result<TransferReceipt> {
        crate::board_id(board)?;
        crate::board_id(destination)?;
        ensure!(
            board != destination && !key.trim().is_empty() && key.len() <= 512,
            IssueError::Invalid("issue transfer destination or key")
        );
        for _ in 0..10 {
            let head = self.stream.get_info().await?.state.last_sequence;
            let from = callers.caller(board).await?.ok_or(AccessError::Denied)?;
            let to = callers.caller(destination).await?.ok_or(AccessError::Denied)?;
            ensure!(
                from.access.principal == to.access.principal && from.actor() == to.actor(),
                AccessError::Denied
            );
            let source = self.issue_book(board).await?;
            let source_board = self.board_state(board).await?;
            let target_board = self.board_state(destination).await?;
            if let Some(prior) = source
                .transfers
                .receipts
                .get(&from.actor())
                .and_then(|keys| keys.get(key))
            {
                let r = &prior.receipt;
                let matches =
                    input == r.source.id || input.trim_start_matches('#').parse::<u64>().ok() == Some(r.source.number);
                ensure!(
                    matches && r.destination.board == destination && expected == prior.expected,
                    IssueError::KeyConflict
                );
                ensure!(
                    can_read(&source_board, &from.access, &prior.channel)
                        && can_read(&target_board, &to.access, &prior.channel),
                    IssueError::Missing
                );
                return Ok(r.clone());
            }
            let issue = source.get(input)?;
            ensure!(
                can_read(&source_board, &from.access, &issue.data.channel),
                IssueError::Missing
            );
            for (rights, who) in [(&source_board, &from), (&target_board, &to)] {
                let permissions = rights.resolve(&who.access, &issue.data.channel).permissions;
                ensure!(
                    permissions.contains(&Permission::Read)
                        && (permissions.contains(&Permission::Manage) || permissions.contains(&Permission::Post)),
                    AccessError::Denied
                );
            }
            ensure!(can_edit(&source_board, &from, issue), AccessError::Denied);
            ensure!(issue.is_open(), TransferError::Closed);
            ensure!(
                !source.work.values().any(|links| links.contains_key(&issue.id)),
                TransferError::LinkedWork
            );
            let discussion = self.thread_state(board, &issue.id).await?;
            ensure!(discussion.task.is_none(), TransferError::Enrolled);
            ensure!(
                !discussion.conversation.locked
                    || source_board
                        .resolve(&from.access, &issue.data.channel)
                        .permissions
                        .contains(&Permission::Manage),
                AccessError::Denied
            );
            ensure!(
                expected.is_none_or(|r| r == issue.revision),
                IssueError::RevisionConflict
            );
            let target = self.issue_book(destination).await?;
            if discussion.messages.len() > 1 {
                let lookups = Box::pin(crate::lookup::Lookups::open(self)).await?;
                let homes = lookups.message_homes(destination).await?;
                for id in discussion.messages.keys().filter(|id| *id != &issue.id) {
                    ensure!(
                        lookups.posted_message(destination, &homes, id).await?.is_none(),
                        TransferError::MessageConflict
                    );
                }
            }
            ensure!(
                !target.issues.contains_key(&issue.id),
                IssueError::Invalid("destination issue identifier collision")
            );
            ensure!(
                self.thread_state(destination, &issue.id).await?.channel.is_none(),
                IssueError::Invalid("destination thread identifier collision")
            );
            let mut next = issue.clone();
            next.pinned = false;
            next.number = target.next_number()?;
            next.revision = next.revision.checked_add(1).context("issue revision overflow")?;
            next.updated_at_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?;
            metadata(&mut next, &source.catalog, &target.catalog)?;
            let suggestions = source
                .suggestions
                .transfer(board, destination, &next, &target.catalog, &from.actor())?;
            let receipt = TransferReceipt {
                source: IssueLocation {
                    board: board.into(),
                    id: issue.id.clone(),
                    number: issue.number,
                },
                destination: IssueLocation {
                    board: destination.into(),
                    id: issue.id.clone(),
                    number: next.number,
                },
                revision: next.revision,
            };
            let (home, home_number) = binding(&self.stream, board, &issue.id)
                .await?
                .map_or_else(|| (board.to_owned(), issue.number), |t| (t.home, t.home_number));
            let transfer = Transfer {
                receipt: receipt.clone(),
                home: home.clone(),
                home_number,
                channel: issue.data.channel.clone(),
                actor: from.actor(),
                key: key.into(),
                expected,
            };
            let id = &issue.id;
            let departed = TransferEvent::Departed(transfer.clone());
            let arrived = TransferEvent::Arrived {
                transfer: transfer.clone(),
                issue: Box::new(next),
            };
            let mut batch = vec![
                Append::new(
                    format!("board.v1.events.{board}.issue.issues"),
                    departed.kind(),
                    &departed,
                )?,
                Append::new(
                    format!("board.v1.events.{destination}.issue.issues"),
                    arrived.kind(),
                    &arrived,
                )?,
                Append::new(format!("board.v1.events.{board}.issue_home.{id}"), "issue.home", &home)?,
                Append::new(
                    format!("board.v1.events.{destination}.issue_home.{id}"),
                    "issue.home",
                    &home,
                )?,
                Append::new(
                    format!("board.v1.events.{home}.issue_owner.{id}"),
                    "issue.owner",
                    &transfer,
                )?,
                Append::new(
                    format!("board.v1.events.{board}.issue_relationships.relationships"),
                    "issue.relocated",
                    &board_domain::issue_relationships::RelationshipEvent::Relocated {
                        previous: id.to_owned(),
                        current: format!("{destination}/{id}"),
                    },
                )?,
                Append::new(
                    format!("board.v1.events.{home}.thread.{id}"),
                    "issue.transfer_fence",
                    &(),
                )?,
                Append::new(
                    format!("board.v1.events.{home}.artifacts.artifacts-{id}"),
                    "issue.transfer_fence",
                    &(),
                )?,
            ];
            for suggestion in suggestions {
                let event = TransferEvent::Suggestion(Box::new(suggestion));
                batch.push(Append::new(
                    format!("board.v1.events.{destination}.issue.issues"),
                    event.kind(),
                    &event,
                )?);
            }
            if !target_board.channels().contains(&issue.data.channel) {
                let channel = board_domain::board::BoardEvent::ChannelCreated {
                    path: issue.data.channel.clone(),
                };
                batch.push(Append::new(
                    format!("board.v1.events.{destination}.board.{destination}"),
                    channel.event_type()?,
                    &channel,
                )?);
            }
            if self.append_batch_at(head, &from.actor(), &batch).await? {
                return Ok(receipt);
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}
