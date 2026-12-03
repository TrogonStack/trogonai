use super::*;
use crate::issue_relationships::IssueRef;

#[derive(Default, Serialize, Deserialize)]
struct DuplicateProjection {
    links: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
}

impl Store {
    pub(crate) async fn duplicate_links(&self, head: u64) -> Result<BTreeMap<String, String>> {
        let projection: DuplicateProjection = self
            .tenant_projection(
                head,
                "board.v1.events.*.issue.issues",
                "tenant.issue_duplicates.v2",
                |mut graph: DuplicateProjection, board, record| {
                    if record.event_type == "issue.transferred_out" {
                        if let super::transfers::TransferEvent::Departed(t) = serde_json::from_slice(record.payload)? {
                            let prior = format!("{}/{}", t.receipt.source.board, t.receipt.source.id);
                            let next = format!("{}/{}", t.receipt.destination.board, t.receipt.destination.id);
                            for endpoint in graph.links.values_mut().chain(graph.aliases.values_mut()) {
                                if *endpoint == prior {
                                    endpoint.clone_from(&next);
                                }
                            }
                            if let Some(target) = graph.links.remove(&prior) {
                                graph.links.insert(next.clone(), target);
                            }
                            graph.aliases.remove(&next);
                            graph.aliases.insert(prior, next);
                        }
                    } else if let Some(event) = IssueEvent::decode(record)?.into_decoded() {
                        let issue = IssueRef {
                            board,
                            id: &event.issue.id,
                        }
                        .qualified();
                        if let IssueStatus::Duplicate { canonical } = &event.issue.data.status {
                            let target = IssueRef::parse(board, canonical)?.qualified();
                            graph
                                .links
                                .insert(issue, graph.aliases.get(&target).cloned().unwrap_or(target));
                        } else {
                            graph.links.remove(&issue);
                        }
                    }
                    Ok(graph)
                },
            )
            .await?;
        Ok(projection.links)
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
            let target = IssueRef::parse(board, canonical)?;
            let Some(owner) = self.logical_issue_board(target.board, target.id).await? else {
                canonical.clear();
                return Ok(issue);
            };
            let visible = if let Some(caller) = callers.caller(&owner).await? {
                self.visible_issue_endpoints(&owner, &caller.access, &[target.id])
                    .await?
                    .is_some()
            } else {
                false
            };
            *canonical = if visible {
                IssueRef {
                    board: &owner,
                    id: target.id,
                }
                .relative(board)
            } else {
                String::new()
            };
        }
        Ok(issue)
    }

    pub(super) async fn readable_target(&self, board: &str, callers: &impl BoardCallers, id: &str) -> Result<String> {
        let target = IssueRef::parse(board, id)?;
        let owner = self.resolve_issue_location(target.board, callers, target.id).await?;
        Ok(IssueRef {
            board: &owner.board,
            id: &owner.id,
        }
        .relative(board))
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
            let head = self.stream.get_info().await?.state.last_sequence;
            cmd.caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
            cmd.board = self.board_state(board).await?;
            let book = self.issue_book(board).await?;
            let source = book.get(id)?;
            ensure!(
                can_read(&cmd.board, &cmd.caller.access, &source.data.channel),
                IssueError::Missing
            );
            if self.thread_state(board, &source.id).await?.conversation.locked {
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
            if self
                .append_board_event_at(
                    head,
                    format!("board.v1.events.{board}.issue.issues"),
                    event.kind(),
                    &cmd.caller.actor(),
                    event.encode()?,
                )
                .await?
            {
                return Ok(event.issue.clone());
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}
