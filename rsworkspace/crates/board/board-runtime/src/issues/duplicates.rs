use super::projection::IssueProjection;
use super::*;
use crate::issue_relationships::IssueRef;
use trogon_decider::EventData;
use trogonai_board_issues_proto::{IssueBookEventCase, state_v1};

#[derive(Default, Deserialize)]
struct DuplicateProjection {
    links: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
}

fn snapshot_links(links: &BTreeMap<String, String>) -> Vec<state_v1::IssueLink> {
    links
        .iter()
        .map(|(source, target)| state_v1::IssueLink {
            source_issue_id: source.clone(),
            target_issue_id: target.clone(),
        })
        .collect()
}

fn restore_links(entries: Vec<state_v1::IssueLink>) -> Result<BTreeMap<String, String>> {
    let mut links = BTreeMap::new();
    for entry in entries {
        for endpoint in [&entry.source_issue_id, &entry.target_issue_id] {
            let reference = IssueRef::parse("", endpoint)?;
            crate::issues::issue_id(reference.id)?;
        }
        ensure!(
            entry.source_issue_id != entry.target_issue_id,
            "self-referential issue link"
        );
        ensure!(
            links.insert(entry.source_issue_id, entry.target_issue_id).is_none(),
            "duplicate issue link key"
        );
    }
    Ok(links)
}

fn validate_acyclic(links: &BTreeMap<String, String>) -> Result<()> {
    let mut checked = BTreeSet::new();
    for source in links.keys() {
        let mut path = BTreeSet::new();
        let mut current = source;
        while !checked.contains(current) {
            let Some(target) = links.get(current) else { break };
            ensure!(path.insert(current), IssueError::DuplicateCycle);
            current = target;
        }
        checked.extend(path);
    }
    Ok(())
}

impl DuplicateProjection {
    fn relocate(&mut self, transfer: &Transfer) {
        let source = &transfer.receipt.source;
        let destination = &transfer.receipt.destination;
        let prior = IssueRef {
            board: &source.board,
            id: &source.id,
        }
        .qualified();
        let next = IssueRef {
            board: &destination.board,
            id: &destination.id,
        }
        .qualified();
        // A return can arrive from a board this store never saw the issue move to.
        let last_known = self.aliases.remove(&next);
        for old in std::iter::once(prior).chain(last_known) {
            for endpoint in self.links.values_mut().chain(self.aliases.values_mut()) {
                if *endpoint == old {
                    endpoint.clone_from(&next);
                }
            }
            if let Some(target) = self.links.remove(&old) {
                self.links.insert(next.clone(), target);
            }
            self.aliases.insert(old, next.clone());
        }
    }
}

impl IssueProjection for DuplicateProjection {
    const FILTER: &str = "trogonai.board.v1.events.*.issue.issues";
    const KEY: &str = "tenant.issue_duplicates.v2";
    type Payload = state_v1::DuplicateLinksSnapshot;

    fn restore(payload: Self::Payload) -> Result<Self> {
        let links = restore_links(payload.links)?;
        validate_acyclic(&links)?;
        let aliases = restore_links(payload.aliases)?;
        for (prior, current) in &aliases {
            ensure!(
                IssueRef::parse("", prior)?.id == IssueRef::parse("", current)?.id,
                "alias changes issue identity"
            );
            ensure!(!aliases.contains_key(current), "unresolved issue alias");
        }
        ensure!(
            links
                .iter()
                .all(|(source, target)| !aliases.contains_key(source) && !aliases.contains_key(target)),
            "duplicate link points to a prior issue location"
        );
        Ok(Self { links, aliases })
    }

    fn snapshot(&self) -> Self::Payload {
        state_v1::DuplicateLinksSnapshot {
            links: snapshot_links(&self.links),
            aliases: snapshot_links(&self.aliases),
        }
    }

    fn apply(&mut self, board: &str, record: EventData<'_>) -> Result<()> {
        let Some(event) = LedgerEvent::decode(record)?.into_decoded() else {
            return Ok(());
        };
        let transfer = match &event.event {
            Some(IssueBookEventCase::TransferredOut(event)) => Some(&event.transfer),
            Some(IssueBookEventCase::TransferredIn(event)) => Some(&event.transfer),
            _ => None,
        };
        if let Some(transfer) = transfer {
            self.relocate(&super::proto::transfer_from_proto(
                transfer.as_option().context("missing transfer")?,
            )?);
        } else if let Some(event) = super::proto::decode_issue(&event)? {
            let issue = IssueRef {
                board,
                id: &event.issue.id,
            }
            .qualified();
            if let IssueStatus::Duplicate { canonical } = &event.issue.data.status {
                let target = IssueRef::parse(board, canonical)?.qualified();
                self.links
                    .insert(issue, self.aliases.get(&target).cloned().unwrap_or(target));
            } else {
                self.links.remove(&issue);
            }
        }
        Ok(())
    }
}

impl Store {
    pub(crate) async fn duplicate_links(&self, head: u64) -> Result<BTreeMap<String, String>> {
        Ok(self.issue_projection::<DuplicateProjection>(head).await?.links)
    }

    pub(super) async fn present_duplicate(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        mut issue: Issue,
    ) -> Result<Issue> {
        self.tenant_definitions()
            .await?
            .present(&mut issue.data.tenant, issue.data.issue_type.is_some());
        if let IssueStatus::Duplicate { canonical } = &mut issue.data.status {
            *canonical = self
                .present_duplicate_target(board, callers, canonical)
                .await?
                .unwrap_or_default();
        }
        Ok(issue)
    }

    pub(super) async fn present_duplicate_target(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        canonical: &str,
    ) -> Result<Option<String>> {
        if canonical.is_empty() {
            return Ok(None);
        }
        let target = IssueRef::parse(board, canonical)?;
        let Some(owner) = self.logical_issue_board(target.board, target.id).await? else {
            return Ok(None);
        };
        let visible = if let Some(caller) = callers.caller(&owner).await? {
            self.visible_issue_endpoints(&owner, &caller.access, &[target.id])
                .await?
                .is_some()
        } else {
            false
        };
        Ok(visible.then(|| {
            IssueRef {
                board: &owner,
                id: target.id,
            }
            .relative(board)
        }))
    }

    pub(super) async fn validate_duplicate_cycle(
        &self,
        head: u64,
        board: &str,
        source_id: &str,
        canonical: &str,
    ) -> Result<()> {
        let target = IssueRef::parse(board, canonical)?.qualified();
        let links = self.duplicate_links(head).await?;
        let mut seen = BTreeSet::from([IssueRef { board, id: source_id }.qualified()]);
        let mut next = Some(&target);
        while let Some(id) = next {
            ensure!(seen.insert(id.clone()), IssueError::DuplicateCycle);
            next = links.get(id);
        }
        Ok(())
    }

    pub(super) async fn guarded_status(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        mut cmd: Mutation,
    ) -> Result<Issue> {
        let Request::Update { id, changes, .. } = &cmd.request else {
            anyhow::bail!("status update requires an issue")
        };
        let requested = changes.iter().rev().find_map(|change| match change {
            IssueChange::Status(status) => Some(status),
            _ => None,
        });
        for _ in 0..10 {
            let family = self.issue_ledgers_last().await?;
            let head = self.stream.get_info().await?.state.last_sequence;
            cmd.caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
            cmd.board = self.board_state(board).await?;
            let (book, at) = self.issue_book_at(board).await?;
            let source = book.get(id)?;
            ensure!(
                can_read(&cmd.board, &cmd.caller.access, &source.data.channel),
                IssueError::Missing
            );
            if self.thread_state(board, &source.thread_id).await?.conversation.locked {
                ensure!(
                    cmd.board
                        .resolve(&cmd.caller.access, &source.data.channel)
                        .permissions
                        .contains(&Permission::Manage),
                    AccessError::Denied
                );
            }
            if let IssueStatus::Duplicate { canonical } = &source.data.status {
                self.readable_target(board, callers, canonical).await?;
            }
            cmd.validated_canonical = match requested {
                Some(IssueStatus::Duplicate { canonical }) => {
                    Some(self.readable_target(board, callers, canonical).await?)
                }
                _ => None,
            };
            let event = Mutation::issue_event(&book, &cmd)?;
            self.validate_tenant_assignment(head, &cmd.request, &book).await?;
            if let Some(canonical) = &cmd.validated_canonical {
                self.validate_duplicate_cycle(head, board, &source.id, canonical)
                    .await?;
            }
            let committed = if cmd.validated_canonical.is_some() {
                self.commit_in_family(board, &cmd, &cmd.caller.actor(), family).await?
            } else {
                self.commit_at(board, &cmd, &cmd.caller.actor(), at).await?
            };
            if committed {
                return Ok(event.issue.clone());
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}
