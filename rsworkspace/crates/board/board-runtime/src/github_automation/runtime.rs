use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use board_domain::board::{Board, Principal};
use board_domain::gateway_ingress::{GatewayIntegration, ProviderLocation};
use board_domain::issue::IssueError;
use board_domain::thread::{Content, ThreadAction, ThreadCommand};
use board_domain::workflow::{
    GITHUB_AUTOMATION_REFERENCE_KIND, GITHUB_AUTOMATION_REFERENCE_PREFIX, Workflow, WorkflowError, WorkflowIntent,
    WorkflowReference, github_automation_reference_id,
};
use board_domain::workflow_step::{WorkflowBaseStatus, WorkflowStepId};

use super::{
    AutomationAccess, AutomationReason, AutomationRule, EvaluationContext, GitHubAutomationInbound,
    GitHubAutomationSnapshot, IssueAutomationFacts, IssueLink, IssueLinkRole, MaintainerAuthority, PendingVerification,
    PullRequestObservation, RepositoryId, RevokeGitHubAutomationLink, SaveGitHubAutomationLink, Settlement,
};
use crate::Store;
use crate::access::{AccessError, Caller};
use crate::clock::clock_ms;
use crate::gateway_ingress::GatewayCommandContext;

mod recovery;

fn validate_rule_targets(workflow: &Workflow, rule: &AutomationRule) -> Result<()> {
    for target in [&rule.draft_target, &rule.review_target, &rule.merge_target] {
        let Some(raw) = &target.step_id else {
            continue;
        };
        let step_id = WorkflowStepId::parse(raw)
            .map_err(|_| board_domain::github_automation::GitHubAutomationError::Invalid("workflow target"))?;
        workflow
            .resolve_explicit(
                &step_id,
                Some(WorkflowBaseStatus::from_issue_status(&target.base_status)),
            )
            .map_err(|_| board_domain::github_automation::GitHubAutomationError::Invalid("workflow target"))?;
    }
    Ok(())
}

fn desired_rule_references(rule: &AutomationRule) -> Vec<WorkflowReference> {
    rule.target_references()
        .into_iter()
        .filter_map(|reference| {
            let step_id = WorkflowStepId::parse(reference.step_id?).ok()?;
            Some(WorkflowReference {
                id: github_automation_reference_id(&reference.rule_id, &reference.transition),
                kind: GITHUB_AUTOMATION_REFERENCE_KIND.into(),
                step_id,
            })
        })
        .collect()
}

fn require_board_maintainer(board: &Board, caller: &Caller) -> Result<()> {
    ensure!(
        matches!(caller.access.principal, Principal::Person(_))
            && caller.profile.is_none()
            && caller.access.delegated_cap.is_none(),
        AccessError::Denied
    );
    ensure!(
        board
            .resolve_board(&caller.access)
            .permissions
            .contains(&board_domain::board::Permission::Manage),
        AccessError::Denied
    );
    Ok(())
}

fn require_channel_maintainer(
    board: &Board,
    caller: &Caller,
    channel: &board_domain::board::ChannelPath,
) -> Result<()> {
    require_board_maintainer(board, caller)?;
    ensure!(
        board
            .resolve(&caller.access, channel)
            .permissions
            .contains(&board_domain::board::Permission::Manage),
        AccessError::Denied
    );
    Ok(())
}

fn parse_repository(value: u64) -> Result<RepositoryId> {
    RepositoryId::new(value).context("repository id must be positive")
}

fn parse_pull_number(value: u64) -> Result<super::PullRequestNumber> {
    super::PullRequestNumber::new(value).context("pull request number must be positive")
}

impl Store {
    pub async fn github_automation_snapshot(&self, board: &str, caller: &Caller) -> Result<GitHubAutomationSnapshot> {
        let board_state = self.board_state(board).await?;
        require_board_maintainer(&board_state, caller)?;
        let state = self.github_automation_state(board).await?;
        let mut links = Vec::new();
        let mut visible_issues = BTreeSet::new();
        let mut visible_pulls = BTreeSet::new();
        for link in state.links.values() {
            let issue = match self.get_issue(board, caller, &link.issue_id).await {
                Ok(issue) => issue,
                Err(error) if recovery::is_unavailable(&error) => continue,
                Err(error) => return Err(error),
            };
            if !board_state
                .resolve(&caller.access, &issue.data.channel)
                .permissions
                .contains(&board_domain::board::Permission::Manage)
            {
                continue;
            }
            visible_issues.insert(link.issue_id.clone());
            visible_pulls.insert(link.pull_key());
            links.push(link.clone());
        }
        Ok(GitHubAutomationSnapshot {
            rule: state.rule.clone(),
            links,
            pull_requests: state
                .pull_requests
                .values()
                .filter(|facts| visible_pulls.contains(&facts.key()))
                .cloned()
                .collect(),
            pending_verifications: state
                .pending_verifications
                .values()
                .filter(|pending| visible_pulls.contains(&pending.key()))
                .cloned()
                .collect(),
            audits: state
                .audits
                .iter()
                .filter(|audit| visible_issues.contains(&audit.issue_id))
                .cloned()
                .rev()
                .collect(),
            notifications: state
                .notifications
                .values()
                .filter(|notification| visible_issues.contains(&notification.issue_id))
                .cloned()
                .collect(),
            target_references: state
                .rule
                .as_ref()
                .map_or_else(Vec::new, |rule| rule.target_references()),
        })
    }

    pub async fn save_github_automation_rule(
        &self,
        board: &str,
        caller: &Caller,
        expected_revision: u64,
        rule: AutomationRule,
    ) -> Result<AutomationRule> {
        let board_state = self.board_state(board).await?;
        require_board_maintainer(&board_state, caller)?;
        rule.validate()?;
        let workflow = self.board_workflow_snapshot(board).await?;
        validate_rule_targets(&workflow, &rule)?;
        if rule.enabled {
            let integration = GatewayIntegration::new("github", &rule.integration_id)?;
            let location = ProviderLocation::github_repository(rule.repository_id.get())?;
            let bound = self
                .gateway_binding(&integration, &location)
                .await?
                .is_some_and(|binding| binding.board_id() == board);
            ensure!(bound, "GitHub repository is not bound to this Board");
        }
        let state = self
            .run_github_automation_intent(board, super::intent::save_rule(expected_revision, rule))
            .await?;
        let saved = state.rule.context("automation rule was not saved")?;
        self.sync_github_automation_references(board, caller, &saved).await?;
        Ok(saved)
    }

    async fn sync_github_automation_references(
        &self,
        board: &str,
        caller: &Caller,
        rule: &AutomationRule,
    ) -> Result<()> {
        let desired = desired_rule_references(rule);
        let desired_ids: BTreeSet<_> = desired.iter().map(|reference| reference.id.clone()).collect();
        let prefix = format!("{GITHUB_AUTOMATION_REFERENCE_PREFIX}{}:", rule.id);
        for _ in 0..10 {
            let workflow = self.board_workflow_snapshot(board).await?;
            let existing: Vec<String> = workflow
                .references
                .values()
                .filter(|reference| {
                    reference.kind == GITHUB_AUTOMATION_REFERENCE_KIND && reference.id.starts_with(&prefix)
                })
                .map(|reference| reference.id.clone())
                .collect();
            let remove: Vec<String> = existing.into_iter().filter(|id| !desired_ids.contains(id)).collect();
            let set: Vec<WorkflowReference> = desired
                .iter()
                .filter(|reference| workflow.references.get(&reference.id) != Some(*reference))
                .cloned()
                .collect();
            if remove.is_empty() && set.is_empty() {
                return Ok(());
            }
            match self
                .change_workflow(
                    board,
                    caller,
                    workflow.revision,
                    WorkflowIntent::SyncReferences { remove, set },
                )
                .await
            {
                Ok(_) => return Ok(()),
                Err(error)
                    if error.chain().any(|cause| {
                        matches!(
                            cause.downcast_ref::<WorkflowError>(),
                            Some(WorkflowError::RevisionConflict)
                        )
                    }) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        anyhow::bail!("workflow references changed repeatedly")
    }

    pub async fn save_github_automation_link(
        &self,
        board: &str,
        caller: &Caller,
        request: SaveGitHubAutomationLink,
    ) -> Result<IssueLink> {
        let issue = self.get_issue(board, caller, &request.issue_id).await?;
        let board_state = self.board_state(board).await?;
        require_channel_maintainer(&board_state, caller, &issue.data.channel)?;
        let repository_id = parse_repository(request.repository_id)?;
        let pull_number = parse_pull_number(request.pull_number)?;
        let role = IssueLinkRole::parse(&request.role).context("unknown GitHub link role")?;
        let state = self.github_automation_state(board).await?;
        if let Some(rule) = &state.rule {
            ensure!(
                !request.confirmed || rule.repository_id == repository_id,
                "confirmed link must use the rule repository"
            );
        } else {
            ensure!(!request.confirmed, "automation rule is not configured");
        }
        let authority = MaintainerAuthority::capture(&caller.access, caller.actor());
        let state = self
            .run_github_automation_intent(
                board,
                super::intent::save_link(
                    request.expected_revision,
                    request.issue_id.clone(),
                    repository_id,
                    pull_number,
                    role,
                    request.confirmed,
                    authority,
                    clock_ms()?,
                ),
            )
            .await?;
        let key = board_domain::github_automation::link_key(repository_id, pull_number, &request.issue_id);
        state.links.get(&key).cloned().context("automation link was not saved")
    }

    pub async fn revoke_github_automation_link(
        &self,
        board: &str,
        caller: &Caller,
        request: RevokeGitHubAutomationLink,
    ) -> Result<()> {
        let issue = self.get_issue(board, caller, &request.issue_id).await?;
        let board_state = self.board_state(board).await?;
        require_channel_maintainer(&board_state, caller, &issue.data.channel)?;
        self.run_github_automation_intent(
            board,
            super::intent::revoke_link(
                request.issue_id,
                parse_repository(request.repository_id)?,
                parse_pull_number(request.pull_number)?,
                request.expected_revision,
            ),
        )
        .await?;
        Ok(())
    }

    pub async fn reevaluate_github_automation(
        &self,
        board: &str,
        caller: &Caller,
        issue_id: Option<&str>,
    ) -> Result<GitHubAutomationSnapshot> {
        let board_state = self.board_state(board).await?;
        require_board_maintainer(&board_state, caller)?;
        if let Some(issue_id) = issue_id {
            let issue = self.get_issue(board, caller, issue_id).await?;
            require_channel_maintainer(&board_state, caller, &issue.data.channel)?;
        }
        let state = self.github_automation_state(board).await?;
        let links: Vec<_> = state
            .links
            .values()
            .filter(|link| issue_id.is_none_or(|id| link.issue_id == id))
            .cloned()
            .collect();
        let rule = state.rule.clone();
        let integration_id = rule.as_ref().map_or("", |rule| rule.integration_id.as_str());
        let repository_bound = match &rule {
            Some(rule) => self.github_rule_bound(board, rule).await?,
            None => false,
        };
        let context = self
            .evaluation_context(
                board,
                caller,
                &links,
                caller.actor(),
                integration_id.to_owned(),
                repository_bound,
            )
            .await?;
        self.run_github_automation_intent(board, super::intent::reevaluate(issue_id.map(str::to_owned), context))
            .await?;
        let scope = issue_id.map_or_else(recovery::RecoveryScope::all, recovery::RecoveryScope::for_issue);
        self.settle_github_automation_scoped(board, caller, &scope).await?;
        self.deliver_github_automation_notifications_scoped(board, caller, &scope)
            .await?;
        self.github_automation_snapshot(board, caller).await
    }

    pub(crate) async fn ingest_github_automation(
        &self,
        context: &GatewayCommandContext<'_>,
        inbound: GitHubAutomationInbound,
    ) -> Result<()> {
        let pull = match &inbound {
            GitHubAutomationInbound::PullRequest(observation) => (observation.repository_id, observation.number),
            GitHubAutomationInbound::Review(review) => (review.repository_id, review.number),
            GitHubAutomationInbound::VerificationPending(pending) => (pending.repository_id, pending.number),
        };
        match inbound {
            GitHubAutomationInbound::PullRequest(observation) => {
                self.observe_github_pull_request(context, observation).await?;
            }
            GitHubAutomationInbound::Review(review) => {
                self.observe_github_review(context, review).await?;
            }
            GitHubAutomationInbound::VerificationPending(pending) => {
                self.mark_github_verification_pending(context, pending).await?;
            }
        }
        let state = self.github_automation_state(context.board).await?;
        let scope = recovery::RecoveryScope::for_pull(&state, pull.0, pull.1, &context.caller.actor());
        self.settle_github_automation_scoped(context.board, context.caller, &scope)
            .await?;
        self.deliver_github_automation_notifications_scoped(context.board, context.caller, &scope)
            .await?;
        Ok(())
    }

    async fn observe_github_pull_request(
        &self,
        context: &GatewayCommandContext<'_>,
        observation: PullRequestObservation,
    ) -> Result<()> {
        let state = self.github_automation_state(context.board).await?;
        let links: Vec<_> = state.links_for_pull(&observation.key()).cloned().collect();
        let repository_bound = context.integration.source() == "github"
            && context.location == &ProviderLocation::github_repository(observation.repository_id.get())?;
        let evaluation = self
            .evaluation_context(
                context.board,
                context.caller,
                &links,
                context.caller.actor(),
                context.integration.integration_id().to_owned(),
                repository_bound,
            )
            .await?;
        self.run_github_automation_intent(
            context.board,
            super::intent::observe_pull_request(observation, evaluation),
        )
        .await?;
        Ok(())
    }

    async fn observe_github_review(
        &self,
        context: &GatewayCommandContext<'_>,
        review: super::ReviewObservation,
    ) -> Result<()> {
        let state = self.github_automation_state(context.board).await?;
        let links: Vec<_> = state.links_for_pull(&review.key()).cloned().collect();
        let repository_bound = context.integration.source() == "github"
            && context.location == &ProviderLocation::github_repository(review.repository_id.get())?;
        let evaluation = self
            .evaluation_context(
                context.board,
                context.caller,
                &links,
                context.caller.actor(),
                context.integration.integration_id().to_owned(),
                repository_bound,
            )
            .await?;
        self.run_github_automation_intent(context.board, super::intent::observe_review(review, evaluation))
            .await?;
        Ok(())
    }

    async fn mark_github_verification_pending(
        &self,
        context: &GatewayCommandContext<'_>,
        pending: PendingVerification,
    ) -> Result<()> {
        let state = self.github_automation_state(context.board).await?;
        let links: Vec<_> = state.links_for_pull(&pending.key()).cloned().collect();
        let repository_bound = context.integration.source() == "github"
            && context.location == &ProviderLocation::github_repository(pending.repository_id.get())?;
        let evaluation = self
            .evaluation_context(
                context.board,
                context.caller,
                &links,
                context.caller.actor(),
                context.integration.integration_id().to_owned(),
                repository_bound,
            )
            .await?;
        self.run_github_automation_intent(
            context.board,
            super::intent::mark_verification_pending(pending, evaluation),
        )
        .await?;
        Ok(())
    }

    async fn github_rule_bound(&self, board: &str, rule: &AutomationRule) -> Result<bool> {
        let Ok(integration) = GatewayIntegration::new("github", &rule.integration_id) else {
            return Ok(false);
        };
        let Ok(location) = ProviderLocation::github_repository(rule.repository_id.get()) else {
            return Ok(false);
        };
        Ok(self
            .gateway_binding(&integration, &location)
            .await?
            .is_some_and(|binding| binding.board_id() == board))
    }

    async fn evaluation_context(
        &self,
        board: &str,
        caller: &Caller,
        links: &[IssueLink],
        actor: String,
        integration_id: String,
        repository_bound: bool,
    ) -> Result<EvaluationContext> {
        let board_state = self.board_state(board).await?;
        let workflow = self.board_workflow_snapshot(board).await?;
        let mut issues = BTreeMap::new();
        let mut access = BTreeMap::new();
        let mut maintainer_access = BTreeMap::new();
        for link in links {
            let issue = match self.get_issue(board, caller, &link.issue_id).await {
                Ok(issue) => issue,
                Err(error) if recovery::is_unavailable(&error) => {
                    maintainer_access.insert(link.key(), false);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let rights = board_state.resolve(&caller.access, &issue.data.channel).permissions;
            access.insert(
                issue.id.clone(),
                AutomationAccess {
                    can_read: rights.contains(&board_domain::board::Permission::Read),
                    can_post: rights.contains(&board_domain::board::Permission::Post),
                    can_manage: rights.contains(&board_domain::board::Permission::Manage),
                },
            );
            let authority = link.confirmed_by.access_context();
            let maintainer = link
                .confirmed_by
                .role_cap
                .contains(&board_domain::board::Permission::Manage)
                && board_state
                    .resolve(&authority, &issue.data.channel)
                    .permissions
                    .contains(&board_domain::board::Permission::Manage);
            maintainer_access.insert(link.key(), maintainer);
            let workflow_step_id = workflow.effective_step_id(&issue);
            issues.insert(
                issue.id.clone(),
                IssueAutomationFacts {
                    issue_id: issue.id,
                    revision: issue.revision,
                    status: issue.data.status,
                    workflow_step_id,
                    assignees: issue.data.assignees,
                    channel: issue.data.channel.as_str().to_owned(),
                },
            );
        }
        Ok(EvaluationContext {
            issues,
            access,
            maintainer_access,
            workflow,
            actor,
            integration_id,
            repository_bound,
            now_ms: clock_ms()?,
        })
    }

    #[cfg(test)]
    async fn settle_github_automation(&self, board: &str, caller: &Caller) -> Result<()> {
        self.settle_github_automation_scoped(board, caller, &recovery::RecoveryScope::all())
            .await
    }

    async fn settle_github_automation_scoped(
        &self,
        board: &str,
        caller: &Caller,
        scope: &recovery::RecoveryScope,
    ) -> Result<()> {
        let actor = caller.actor();
        let state = self.github_automation_state(board).await?;
        let operation_ids: Vec<_> = state
            .operations
            .values()
            .filter(|operation| operation.state == super::OperationState::Pending && operation.blocked_reason.is_none())
            .filter(|operation| scope.includes_issue(&operation.issue_id))
            .filter(|operation| operation.actor == actor)
            .map(|operation| operation.id.clone())
            .collect();
        for operation_id in operation_ids {
            let state = self.github_automation_state(board).await?;
            let Some(operation) = state.operations.get(&operation_id).cloned() else {
                continue;
            };
            if operation.state != super::OperationState::Pending || operation.blocked_reason.is_some() {
                continue;
            }
            let context = self.recovery_context(board, caller, &actor, &state, &operation).await?;
            // A crash can leave the issue write committed but its settlement pending.
            // Recover that exact revision even if the rule or the issue has since changed.
            if context
                .issue
                .as_ref()
                .is_none_or(|issue| issue.revision != operation.expected_issue_revision)
                && let Some(issue_revision) = self
                    .github_automation_applied_revision(board, caller, &operation)
                    .await?
            {
                self.run_github_automation_intent(
                    board,
                    super::intent::settle(
                        operation.id,
                        Settlement::Applied {
                            issue_revision,
                            previous_step_id: operation.previous_step_id,
                            resulting_step_id: operation.target.step_id,
                        },
                        clock_ms()?,
                    ),
                )
                .await?;
                continue;
            }
            match recovery::decide(&operation, context) {
                recovery::RecoveryDecision::Apply => {
                    match self.apply_github_automation_status(board, caller, &operation).await {
                        Ok(issue) => {
                            self.run_github_automation_intent(
                                board,
                                super::intent::settle(
                                    operation.id.clone(),
                                    Settlement::Applied {
                                        issue_revision: issue.revision,
                                        previous_step_id: operation.previous_step_id.clone(),
                                        resulting_step_id: issue.workflow_step_id.as_ref().map(ToString::to_string),
                                    },
                                    clock_ms()?,
                                ),
                            )
                            .await?;
                        }
                        Err(error)
                            if error.chain().any(|cause| {
                                matches!(cause.downcast_ref::<IssueError>(), Some(IssueError::RevisionConflict))
                            }) =>
                        {
                            self.run_github_automation_intent(
                                board,
                                super::intent::settle(
                                    operation.id.clone(),
                                    Settlement::Skipped {
                                        reason: AutomationReason::ManualOverride,
                                    },
                                    clock_ms()?,
                                ),
                            )
                            .await?;
                        }
                        Err(error)
                            if error.chain().any(|cause| {
                                matches!(cause.downcast_ref::<AccessError>(), Some(AccessError::Denied))
                            }) =>
                        {
                            self.run_github_automation_intent(
                                board,
                                super::intent::block(
                                    operation.id.clone(),
                                    AutomationReason::PermissionChanged,
                                    clock_ms()?,
                                ),
                            )
                            .await?;
                        }
                        Err(error)
                            if error.chain().any(|cause| {
                                matches!(cause.downcast_ref::<IssueError>(), Some(IssueError::Missing))
                            }) =>
                        {
                            self.run_github_automation_intent(
                                board,
                                super::intent::settle(
                                    operation.id.clone(),
                                    Settlement::Skipped {
                                        reason: AutomationReason::IssueUnavailable,
                                    },
                                    clock_ms()?,
                                ),
                            )
                            .await?;
                        }
                        Err(error) => return Err(error),
                    }
                }
                recovery::RecoveryDecision::Skip(reason) => {
                    self.run_github_automation_intent(
                        board,
                        super::intent::settle(operation.id.clone(), Settlement::Skipped { reason }, clock_ms()?),
                    )
                    .await?;
                }
                recovery::RecoveryDecision::Block(reason) => {
                    self.run_github_automation_intent(
                        board,
                        super::intent::block(operation.id.clone(), reason, clock_ms()?),
                    )
                    .await?;
                }
                recovery::RecoveryDecision::Defer => {}
            }
        }
        Ok(())
    }

    async fn recovery_context<'a>(
        &self,
        board: &str,
        caller: &Caller,
        caller_actor: &'a str,
        state: &'a super::GitHubAutomationState,
        operation: &super::TransitionOperation,
    ) -> Result<recovery::RecoveryContext<'a>> {
        let link = state.links.get(&operation.link_key);
        let workflow = self.board_workflow_snapshot(board).await?;
        let mut issue_facts = None;
        let mut issue_denied = false;
        let mut access = AutomationAccess::default();
        let mut maintainer_access = false;
        match self.get_issue(board, caller, &operation.issue_id).await {
            Ok(issue) => {
                let board_state = self.board_state(board).await?;
                let rights = board_state.resolve(&caller.access, &issue.data.channel).permissions;
                access = AutomationAccess {
                    can_read: rights.contains(&board_domain::board::Permission::Read),
                    can_post: rights.contains(&board_domain::board::Permission::Post),
                    can_manage: rights.contains(&board_domain::board::Permission::Manage),
                };
                if let Some(link) = link {
                    let authority = link.confirmed_by.access_context();
                    maintainer_access = link
                        .confirmed_by
                        .role_cap
                        .contains(&board_domain::board::Permission::Manage)
                        && board_state
                            .resolve(&authority, &issue.data.channel)
                            .permissions
                            .contains(&board_domain::board::Permission::Manage);
                }
                issue_facts = Some(IssueAutomationFacts {
                    workflow_step_id: workflow.effective_step_id(&issue),
                    issue_id: issue.id,
                    revision: issue.revision,
                    status: issue.data.status,
                    assignees: issue.data.assignees,
                    channel: issue.data.channel.as_str().to_owned(),
                });
            }
            Err(error) if recovery::is_access_denied(&error) => issue_denied = true,
            Err(error) if recovery::is_missing(&error) => {
                issue_denied = self.issue_exists(board, &operation.issue_id).await?;
            }
            Err(error) => return Err(error),
        }
        let repository_bound = match state.rule.as_ref() {
            Some(rule) => self.github_rule_bound(board, rule).await?,
            None => false,
        };
        Ok(recovery::RecoveryContext {
            workflow,
            state,
            rule: state.rule.as_ref(),
            link,
            issue: issue_facts,
            issue_denied,
            access,
            maintainer_access,
            repository_bound,
            caller_actor,
        })
    }

    #[cfg(test)]
    async fn deliver_github_automation_notifications(&self, board: &str, caller: &Caller) -> Result<()> {
        self.deliver_github_automation_notifications_scoped(board, caller, &recovery::RecoveryScope::all())
            .await
    }

    async fn deliver_github_automation_notifications_scoped(
        &self,
        board: &str,
        caller: &Caller,
        scope: &recovery::RecoveryScope,
    ) -> Result<()> {
        let state = self.github_automation_state(board).await?;
        for notification in state
            .notifications
            .values()
            .filter(|notification| !notification.sent && scope.includes_notification(notification))
        {
            let rule_is_current = state
                .rule
                .as_ref()
                .is_some_and(|rule| rule.enabled && rule.repository_id == notification.repository_id);
            if !rule_is_current {
                self.run_github_automation_intent(
                    board,
                    super::intent::mark_notification_sent(notification.id.clone()),
                )
                .await?;
                continue;
            }
            let link_key = board_domain::github_automation::link_key(
                notification.repository_id,
                notification.pull_number,
                &notification.issue_id,
            );
            let Some(link) = state.links.get(&link_key).filter(|link| link.confirmed) else {
                self.run_github_automation_intent(
                    board,
                    super::intent::mark_notification_sent(notification.id.clone()),
                )
                .await?;
                continue;
            };
            if notification.reason != AutomationReason::PullRequestClosedUnmerged {
                continue;
            }
            let pull_key =
                board_domain::github_automation::pull_key(notification.repository_id, notification.pull_number);
            let Some(facts) = state.pull_requests.get(&pull_key) else {
                continue;
            };
            if facts.state != "closed" || facts.merged {
                self.run_github_automation_intent(
                    board,
                    super::intent::mark_notification_sent(notification.id.clone()),
                )
                .await?;
                continue;
            }
            let issue = match self.get_issue(board, caller, &notification.issue_id).await {
                Ok(issue) => issue,
                Err(error) if recovery::is_unavailable(&error) => continue,
                Err(error) => return Err(error),
            };
            if !issue.is_open() || !issue.data.assignees.contains(&notification.assignee) {
                self.run_github_automation_intent(
                    board,
                    super::intent::mark_notification_sent(notification.id.clone()),
                )
                .await?;
                continue;
            }
            let board_state = self.board_state(board).await?;
            let rights = board_state.resolve(&caller.access, &issue.data.channel).permissions;
            if !rights.contains(&board_domain::board::Permission::Post) {
                continue;
            }
            let authority = link.confirmed_by.access_context();
            let maintainer = link
                .confirmed_by
                .role_cap
                .contains(&board_domain::board::Permission::Manage)
                && board_state
                    .resolve(&authority, &issue.data.channel)
                    .permissions
                    .contains(&board_domain::board::Permission::Manage);
            if !maintainer {
                self.run_github_automation_intent(
                    board,
                    super::intent::mark_notification_sent(notification.id.clone()),
                )
                .await?;
                continue;
            }
            let content = Content {
                markdown: format!(
                    "GitHub pull request #{} in repository {} was closed without merging. @{}",
                    notification.pull_number.get(),
                    notification.repository_id.get(),
                    notification.assignee
                ),
                ..Default::default()
            };
            let command = ThreadCommand {
                can_write_locked: false,
                actor_is_workload: matches!(caller.access.principal, Principal::Workload(_)),
                actor_profile: None,
                thread_id: issue.id.clone(),
                actor: caller.actor(),
                idempotency_key: Some(format!("board.github-automation.notify.{}", notification.id)),
                action: ThreadAction::Reply {
                    id: notification_reply_id(&notification.id),
                    no_sync: None,
                    reply_to: None,
                    after: None,
                    content,
                    labels: Default::default(),
                },
            };
            match self.thread(board, &command).await {
                Ok(_) => {
                    self.run_github_automation_intent(
                        board,
                        super::intent::mark_notification_sent(notification.id.clone()),
                    )
                    .await?;
                }
                Err(error)
                    if crate::gateway_ingress::is_duplicate_event_id(&error)
                        || error.chain().any(|cause| {
                            matches!(
                                cause.downcast_ref::<board_domain::thread::ThreadError>(),
                                Some(board_domain::thread::ThreadError::AlreadyApplied { .. })
                            )
                        }) =>
                {
                    self.run_github_automation_intent(
                        board,
                        super::intent::mark_notification_sent(notification.id.clone()),
                    )
                    .await?;
                }
                Err(error) => {
                    tracing::warn!(%error, notification = notification.id, "GitHub automation notification deferred");
                }
            }
        }
        Ok(())
    }
}

fn notification_reply_id(notification_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(notification_id.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    format!("msg-{}", ulid::Ulid::from_bytes(bytes).to_string().to_ascii_lowercase())
}

#[cfg(test)]
#[path = "runtime/recovery_tests.rs"]
mod recovery_tests;
