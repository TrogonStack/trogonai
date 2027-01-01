//! A scoped production child host driven by the terminal's cooperative turn.
use crate::bindings::trogonstack::trogonai::authority_reads;
use crate::constants::MAX_PROGRESS_EVENTS;
use futures_util::FutureExt;
use futures_util::future::poll_fn;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Poll, Waker};
use trogonai_harness_acp::prompt::permission_option::PermissionOption;
use trogonai_harness_agent::parallel_execution::ToolRunError;
use trogonai_harness_agent::prompt_queue::AgentTurnSettings;
use trogonai_harness_agent::tool_contracts::{ToolExecutionRequest, ToolExecutionResult};
use trogonai_harness_agent::tool_presentation::ToolLifecycleSink;
use trogonai_harness_contracts::{PermissionMode, Tool, ToolContext, ToolError};
use trogonai_harness_guest_backend::terminal_backend::TerminalChildTurn;
use trogonai_harness_host::CancelToken;
use trogonai_harness_output::session_event::{PermissionRequestId, SessionEvent, SessionObserver};
use trogonai_harness_permissions::{PermissionRequest, PermissionRuleSet, PromptAnswer, SessionGrants};
use trogonai_harness_types::{ModelId, SessionId, ToolCall, ToolLifecycleEvent, ToolLifecycleId, TurnId};

struct Approval {
    id: PermissionRequestId,
    call: ToolCall,
    /// The command line the child's call would run, as the child was shown it.
    command: Option<String>,
    /// What the child's repository would make that command run.
    repository_git_programs: Vec<String>,
    repository_git_programs_incomplete: bool,
}

impl Approval {
    /// The question the child asked, put to the person at the terminal.
    ///
    /// A command is asked about as its command line, beside what the git
    /// config of the repository it runs in would make it run. The child
    /// worked that out where the command runs; the terminal's own workspace
    /// is not where the child's command would run, so it cannot work it out
    /// again. A call that runs no command is asked about by its name and
    /// arguments.
    fn question(&self) -> Option<PermissionRequest> {
        let request = match &self.command {
            Some(command) => PermissionRequest::new(0, crate::interaction::label(&self.call))
                .ok()?
                .about_a_command(command.clone()),
            None => crate::interaction::described(&self.call)?,
        };
        Some(request.showing_repository_git_programs(
            self.repository_git_programs.clone(),
            self.repository_git_programs_incomplete,
        ))
    }

    /// The child's call, known to run `command` in the host's workspace.
    ///
    /// A child that runs a command through a host tool cannot tell what it
    /// runs: it holds no repository to read. The host runs that command in
    /// its own workspace, and says what its git config would make it run.
    fn in_workspace(self, command: String, shown: Option<crate::workspace_command::HostGitPrograms>) -> Self {
        let (repository_git_programs, repository_git_programs_incomplete) =
            shown.map_or((Vec::new(), false), |shown| (shown.programs, shown.incomplete));
        Self {
            command: Some(command),
            repository_git_programs,
            repository_git_programs_incomplete,
            ..self
        }
    }

    /// The child's call, asked about as the command it runs in the host's
    /// workspace when it runs one through a host tool and did not say so.
    async fn about_host_workspace(self, tools: &trogonai_harness_tooling::Registry) -> Self {
        if self.command.is_some() {
            return self;
        }
        let Some(command) = tools
            .get(&self.call.name)
            .and_then(|tool| crate::workspace_command::command_line(tool.as_ref(), &self.call))
        else {
            return self;
        };
        let shown = crate::workspace_command::host_git_programs(&command).await;
        self.in_workspace(command, shown)
    }
}

struct ChildObserver {
    active: RefCell<Option<Rc<Requests>>>,
    cancel: CancelToken,
}

impl ChildObserver {
    fn new(cancel: CancelToken) -> Self {
        Self {
            active: RefCell::new(None),
            cancel,
        }
    }

    // ACP emits permission events synchronously with the nested tool's ID,
    // not the parent subagent call's ID. Only the polling invocation owns them.
    async fn drive<T>(&self, requests: &Rc<Requests>, execution: impl Future<Output = T>) -> T {
        let mut execution = std::pin::pin!(execution);
        poll_fn(|cx| {
            let previous = self.active.replace(Some(Rc::clone(requests)));
            let outcome = execution.as_mut().poll(cx);
            self.active.replace(previous);
            outcome
        })
        .await
    }
}

struct Requests {
    pending: RefCell<Option<Approval>>,
    waker: RefCell<Option<Waker>>,
    progress: RefCell<VecDeque<String>>,
    progress_waker: RefCell<Option<Waker>>,
    lifecycle: ToolLifecycleId,
}
impl SessionObserver for ChildObserver {
    fn observe(&self, _: &SessionId, turn: TurnId, event: SessionEvent) {
        let active = self.active.borrow();
        let Some(requests) = active.as_ref().filter(|requests| requests.lifecycle.turn == turn) else {
            if matches!(event, SessionEvent::PermissionRequested { .. }) {
                self.cancel.cancel();
            }
            return;
        };
        match event {
            SessionEvent::PermissionRequested {
                request_id,
                call_id,
                tool_name,
                arguments_json,
                command,
                repository_git_programs,
                repository_git_programs_incomplete,
            } => {
                if requests.pending.borrow().is_some() {
                    self.cancel.cancel();
                    return;
                }
                *requests.pending.borrow_mut() = Some(Approval {
                    id: request_id,
                    call: ToolCall::local(call_id, tool_name, arguments_json),
                    command,
                    repository_git_programs,
                    repository_git_programs_incomplete,
                });
                if let Some(waker) = requests.waker.borrow_mut().take() {
                    waker.wake();
                }
            }
            SessionEvent::ToolOutput {
                call_id,
                text: Some(text),
            } if call_id.as_ref() == Some(&requests.lifecycle.call) => {
                let mut progress = requests.progress.borrow_mut();
                if progress.len() == MAX_PROGRESS_EVENTS {
                    progress.pop_front();
                }
                progress.push_back(text);
                if let Some(waker) = requests.progress_waker.borrow_mut().take() {
                    waker.wake();
                }
            }
            _ => {}
        }
    }
}
impl Requests {
    fn new(lifecycle: ToolLifecycleId) -> Self {
        Self {
            pending: RefCell::new(None),
            waker: RefCell::new(None),
            progress: RefCell::new(VecDeque::new()),
            progress_waker: RefCell::new(None),
            lifecycle,
        }
    }

    async fn next(&self) -> Approval {
        poll_fn(|cx| {
            if let Some(request) = self.pending.borrow_mut().take() {
                return Poll::Ready(request);
            }
            *self.waker.borrow_mut() = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }

    async fn next_progress(&self) -> String {
        poll_fn(|cx| {
            if let Some(progress) = self.progress.borrow_mut().pop_front() {
                return Poll::Ready(progress);
            }
            *self.progress_waker.borrow_mut() = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

pub(crate) struct ParentTurn<'a> {
    pub session: &'a SessionId,
    pub model: &'a ModelId,
    pub id: TurnId,
    pub permission: PermissionMode,
    pub settings: &'a AgentTurnSettings,
    pub rules: &'a PermissionRuleSet,
    pub grants: &'a SessionGrants,
}

pub(crate) struct Children {
    binding: TerminalChildTurn,
    pub tool: Arc<dyn Tool>,
    observer: Rc<ChildObserver>,
}
impl Children {
    pub async fn load(parent: ParentTurn<'_>, cancel: CancelToken) -> Result<Option<Self>, String> {
        let ParentTurn {
            session,
            model,
            id: turn,
            permission,
            settings,
            rules,
            grants,
        } = parent;
        match authority_reads::open(session.as_str().to_owned()).await {
            Ok(reader) => drop(reader),
            Err(authority_reads::ReadError::Unavailable | authority_reads::ReadError::Unauthorized) => return Ok(None),
            Err(error) => return Err(format!("child authority admission: {error:?}")),
        }
        let binding = TerminalChildTurn::load(session, model, turn, permission, settings, rules, grants).await?;
        let observer = Rc::new(ChildObserver::new(cancel));
        binding.observe(observer.clone()).await;
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the terminal and typed child provider use one guest executor"
        )]
        let tool = Arc::new(trogonai_harness_tools::subagent::SubagentTool::new().managed_by(binding.provider()));
        Ok(Some(Self {
            binding,
            tool,
            observer,
        }))
    }
    pub async fn execute(
        &self,
        request: &ToolExecutionRequest<'_>,
        context: &ToolContext,
        interaction: &crate::interaction::Interaction,
        host_tools: &trogonai_harness_tooling::Registry,
        feedback: &crate::agent_turn::feedback::TurnFeedback<'_>,
    ) -> Result<ToolExecutionResult, ToolRunError> {
        if context.cancel.is_cancelled() {
            self.binding.cancel();
            return Err(ToolRunError::Cancelled);
        }
        let lifecycle = request
            .lifecycle_id
            .clone()
            .ok_or_else(|| ToolRunError::Failed("child call has no lifecycle identity".into()))?;
        let arguments = serde_json::from_str(&request.call.arguments_json)
            .map_err(|error| ToolRunError::Failed(error.to_string()))?;
        let requests = Rc::new(Requests::new(lifecycle.clone()));
        let provider = self.binding.provider();
        let invocation = provider.enter_invocation(&request.call, lifecycle.clone());
        let execution = self.observer.drive(&requests, self.tool.call(arguments, context));
        let approvals = async {
            loop {
                let approval = requests.next().await.about_host_workspace(host_tools).await;
                let answer = match approval.question() {
                    Some(question) => interaction.approve_child(question, &context.cancel).await,
                    None => None,
                };
                if context.cancel.is_cancelled() {
                    self.binding.cancel();
                    return Err(ToolRunError::Cancelled);
                }
                let choice = match answer {
                    Some(PromptAnswer::Once) => PermissionOption::AllowOnce,
                    Some(PromptAnswer::Always) => PermissionOption::AllowAlways,
                    _ => PermissionOption::RejectOnce,
                };
                if !self.binding.respond(approval.id, choice) {
                    return Err(ToolRunError::Failed("child approval is no longer pending".into()));
                }
            }
        };
        let cancelled = context.cancel.cancelled().fuse();
        let execution = execution.fuse();
        let approvals = approvals.fuse();
        futures_util::pin_mut!(cancelled, execution, approvals);
        let result = loop {
            let progress = requests.next_progress().fuse();
            futures_util::pin_mut!(progress);
            futures_util::select_biased! {
                _ = cancelled => {
                    self.binding.cancel();
                    let _ = execution.await;
                    break Err(ToolRunError::Cancelled);
                }
                outcome = execution => {
                    break match outcome {
                        Ok(outcome) => Ok(ToolExecutionResult::success(outcome.content)),
                        Err(ToolError::Cancelled) => Err(ToolRunError::Cancelled),
                        Err(error) => Ok(ToolExecutionResult::failure(error.to_string())),
                    };
                }
                error = approvals => {
                    self.binding.cancel();
                    let _ = execution.await;
                    break error;
                }
                text = progress => {
                    let _ = feedback.push(ToolLifecycleEvent::Progress { id: lifecycle.clone(), text });
                }
            }
        };
        for text in requests.progress.take() {
            let _ = feedback.push(ToolLifecycleEvent::Progress {
                id: lifecycle.clone(),
                text,
            });
        }
        let result = result?;
        Ok(ToolExecutionResult {
            subagent_completion: invocation.take_completion(),
            ..result
        })
    }
}

impl crate::Runtime {
    pub(crate) async fn child_host_available(&self) -> Result<bool, String> {
        let id = {
            let mut state = self.session_state.borrow_mut();
            state
                .persistence
                .commit_host_session()
                .map_err(|error| error.to_string())?;
            state
                .persistence
                .active_session_id()
                .cloned()
                .ok_or("terminal has no parent session")?
        };
        self.policies
            .sync_session(&self.workspace_root, Some((id.clone(), true)))
            .await;
        match authority_reads::open(id.as_str().to_owned()).await {
            Ok(reader) => {
                drop(reader);
                Ok(true)
            }
            Err(authority_reads::ReadError::Unavailable | authority_reads::ReadError::Unauthorized) => Ok(false),
            Err(error) => Err(format!("child authority admission: {error:?}")),
        }
    }
}

#[cfg(test)]
mod tests;
