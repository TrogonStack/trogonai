use super::*;
use crate::core::trogonstack::trogonai::scheduler_transactions::{RecordKind as K, TransactionError as E};
use crate::json_object::object;
use trogonai_harness_subagent::communication::{ApprovalResponse, ApprovalStatus};
use trogonai_harness_subagent::{
    child_state::ActiveWork,
    command::Command,
    control_store, create_store,
    fingerprint::{OperationRequestFingerprintInput, RequestFingerprint},
    name::OperationId,
    tool_host::managed::{ManagedAdmission, admit_managed_work},
};
use trogonai_harness_tools::subagent::{Call, decode_call};

/// The receipt a `create` operation leaves behind.
pub(super) fn create_receipt(
    operation: &str,
    child: &str,
    fingerprint: String,
    arguments: serde_json::Value,
    defaults: serde_json::Value,
    permission_mode: serde_json::Value,
) -> serde_json::Value {
    object([
        ("kind", serde_json::Value::from("create")),
        ("operation", serde_json::Value::from(operation)),
        ("child", serde_json::Value::from(child)),
        ("fingerprint", serde_json::Value::from(fingerprint)),
        ("arguments", arguments),
        ("defaults", defaults),
        ("permission_mode", permission_mode),
    ])
}

/// The receipt a `managed` operation leaves behind.
pub(super) fn managed_receipt(
    operation: &str,
    child: &str,
    startup: serde_json::Value,
    registry: serde_json::Value,
) -> serde_json::Value {
    object([
        ("kind", serde_json::Value::from("managed")),
        ("operation", serde_json::Value::from(operation)),
        ("child", serde_json::Value::from(child)),
        ("startup", startup),
        ("registry", registry),
    ])
}

impl NativeRecordTransaction {
    #[expect(
        clippy::expect_used,
        reason = "receipt fields are plain data types that always serialize as JSON"
    )]
    pub(super) async fn prepare_application_operation(
        &mut self,
        kind: K,
        operation: String,
        proposed_child: String,
        timestamp_ms: i64,
    ) -> Result<String, E> {
        let slot = usize::from(matches!(kind, K::Managed));
        if !self.writable || (self._lock.is_none() && self.scope_locks[slot].upgrade().is_none()) {
            return Err(E::Unauthorized);
        }
        let root = self.authority.root().ok_or(E::Unauthorized)?;
        if !matches!(kind, K::Control) && self.id != root {
            return Err(E::Unauthorized);
        }
        let operation_id = OperationId::new(&operation).map_err(|_| E::Unauthorized)?;
        let mut child = SessionId::new(proposed_child).map_err(|_| E::Unauthorized)?;
        if let Some(bound) = self
            .authority
            .application(|app| Ok(app.bound_child(&operation)))
            .map_err(|_| E::Unauthorized)?
        {
            child = bound;
        }
        let mut registry = if matches!(kind, K::Managed) {
            Some(
                trogonai_harness_subagent::child_state::Store::new(&mut self.capability, self.id.clone())
                    .load()
                    .await
                    .map_err(|_| E::InvalidRecord)?,
            )
        } else {
            None
        };
        if let Some(held) = registry.as_mut().and_then(|r| r.find_by_operation(&operation)) {
            child = held.id.clone();
            if held.active.is_none() || self.authority.managed(&held.id).as_ref() == Some(held) {
                return Ok(child.as_str().to_owned());
            }
        }
        let observed = self
            .authority
            .application(|app| app.operation(record_slot(kind) as u8, &operation, &child))
            .map_err(|_| E::Unauthorized)?;
        let args = serde_json::from_str(&observed.call.arguments_json).map_err(|_| E::InvalidRecord)?;
        let call = decode_call(&args).map_err(|_| E::InvalidRecord)?;
        let mut root_capability = self
            .sessions
            .session_store()
            .open_subagent_control_read_only(&root)
            .await
            .map_err(|_| E::Unauthorized)?;
        let reservations = create_store::Store::new(&mut root_capability, root.clone())
            .load_optional()
            .await
            .map_err(|_| E::InvalidRecord)?
            .ok_or(E::Unauthorized)?;
        if !reservations.has_outstanding(&operation_id) && reservations.find(&operation_id).is_none() {
            return Err(E::Unauthorized);
        }
        let now = UnixMillis::from_system_time(self.sessions.host().clock.now()).ok_or(E::Unavailable)?;
        if timestamp_ms > now.as_millis() || now.as_millis().saturating_sub(timestamp_ms) > 300_000 {
            return Err(E::Unauthorized);
        }
        let parent = self
            .sessions
            .load_encoded(&root)
            .await
            .map_err(|_| E::Unavailable)?
            .ok_or(E::NotFound)?;
        let parent = trogonai_harness_session::durable_state_codec::decode_state(
            std::str::from_utf8(&parent.value).map_err(|_| E::InvalidRecord)?,
            Default::default(),
        )
        .map_err(|_| E::InvalidRecord)?;
        match kind {
            K::Reservation => {
                let Call::Command(Command::Create(mut create)) = call else {
                    return Err(E::Unauthorized);
                };
                let requested = create
                    .permission_mode_explicit
                    .then_some(create.configuration.permission_mode);
                let mode = trogonai_harness_subagent::authority::admit_child_permission(observed.mode, requested)
                    .map_err(|_| E::Unauthorized)?;
                if !create.permission_mode_explicit {
                    create.configuration.permission_mode = mode;
                }
                if create.configuration.model.is_none() {
                    create.configuration.model = Some(parent.preferences.model);
                }
                if create.configuration.effort.is_none() {
                    create.configuration.effort = Some(parent.preferences.effort);
                }
                let command = Command::Create(create.clone());
                let fingerprint = RequestFingerprint::of(&OperationRequestFingerprintInput {
                    command: &command,
                    actor_id: root.as_str(),
                    target_id: "",
                    source_id: None,
                    effective_parent_id: Some(root.as_str()),
                });
                let entry = create_store::Entry {
                    operation_id,
                    request_fingerprint: fingerprint,
                    child_id: child.clone(),
                };
                if let Some(prior) = reservations.find(&entry.operation_id) {
                    if prior != &entry {
                        return Err(E::Unauthorized);
                    }
                } else if self
                    .sessions
                    .load_encoded(&child)
                    .await
                    .map_err(|_| E::Unavailable)?
                    .is_some()
                {
                    return Err(E::Unauthorized);
                }
                let defaults = trogonai_harness_subagent::tool_host::options::Defaults {
                    provider: observed.route,
                    model: create.configuration.model.clone().ok_or(E::InvalidRecord)?,
                    effort: create.configuration.effort.clone().ok_or(E::InvalidRecord)?,
                    fast_mode: parent.preferences.fast_mode,
                    service_tier: parent.preferences.service_tier,
                    conversation_language: parent.conversation_language,
                };
                let receipt = create_receipt(
                    &operation,
                    child.as_str(),
                    fingerprint.as_hash().to_string(),
                    serde_json::to_value(&args).expect("create arguments serialize"),
                    serde_json::to_value(&defaults).expect("create defaults serialize"),
                    serde_json::to_value(create.configuration.permission_mode).expect("a permission mode serializes"),
                );
                application_receipts::remember(&self.sessions, &root, receipt).await?;
                self.authority
                    .admit_child(root, entry, create.configuration)
                    .map_err(|_| E::Unauthorized)?;
                Ok(child.as_str().to_owned())
            }
            K::Managed => {
                let request = match call {
                    Call::Request(request) => request,
                    Call::Command(command) => {
                        trogonai_harness_subagent::model_contract::managed_request_from_command(&command)
                            .ok_or(E::Unauthorized)?
                    }
                };
                let active = ActiveWork {
                    id: operation.clone(),
                    request_fingerprint: trogonai_harness_subagent::model_contract::request_fingerprint(&request),
                    message: request
                        .run_task()
                        .or_else(|| request.message_text())
                        .ok_or(E::InvalidRecord)?
                        .to_owned(),
                    root_user_intent_context: String::new(),
                    root_user_messages: Vec::new(),
                    root_user_evidence_complete: false,
                    permission_mode: observed.mode,
                    created_at_ms: timestamp_ms,
                };
                let mut registry = registry.take().ok_or(E::InvalidRecord)?;
                let prior = registry.children.iter().find(|held| held.id == child).cloned();
                if prior.is_none()
                    && self
                        .sessions
                        .load_encoded(&child)
                        .await
                        .map_err(|_| E::Unavailable)?
                        .is_some()
                {
                    return Err(E::Unauthorized);
                }
                let admission = admit_managed_work(
                    &mut registry,
                    &request,
                    &operation,
                    active,
                    child.clone(),
                    // The guest already applied the running cap before proposing this
                    // admission; this replay only checks the registry agrees with it.
                    trogonai_harness_subagent::tool_host::managed::RunningCapacity::Available,
                    |_| false,
                    |_| Ok(()),
                )
                .map_err(|_| E::InvalidRecord)?;
                // A full registry used to fail the replay above; keep refusing it rather than
                // answering as if the child had been admitted.
                if let ManagedAdmission::Rejected { code, .. } = &admission
                    && *code == trogonai_harness_subagent::child_limit::ChildLimit::ChildCount.code()
                {
                    return Err(E::InvalidRecord);
                }
                let ManagedAdmission::Ready { child_id } = admission else {
                    return Ok(child.as_str().to_owned());
                };
                let expected = registry
                    .children
                    .into_iter()
                    .find(|held| held.id == child_id)
                    .ok_or(E::InvalidRecord)?;
                if let Some(prior) = prior
                    && prior == expected
                {
                    return Ok(expected.id.as_str().to_owned());
                }
                let base = trogonai_harness_subagent::tool_host::options::Defaults {
                    provider: observed.route,
                    model: parent.preferences.model,
                    effort: parent.preferences.effort,
                    fast_mode: parent.preferences.fast_mode,
                    service_tier: parent.preferences.service_tier,
                    conversation_language: parent.conversation_language,
                };
                let overrides = request.override_();
                let defaults = trogonai_harness_subagent::tool_host::managed::effective_defaults(
                    &base,
                    &trogonai_harness_subagent::tool_host::managed::DefaultsOverride {
                        model: overrides.model.as_ref(),
                        effort: overrides.effort,
                    },
                    overrides.model.as_ref(),
                );
                let startup =
                    trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::ManagedChildRequest {
                        parent: root.clone(),
                        child: expected.id.clone(),
                        work: operation.clone(),
                        defaults,
                        request,
                        permission_mode: observed.mode,
                        timestamp: UnixMillis::new(timestamp_ms),
                    };
                let proof_registry = trogonai_harness_subagent::child_state::Registry {
                    parent_id: root.clone(),
                    generation: expected.work_generation,
                    children: vec![expected.clone()],
                };
                let receipt = managed_receipt(
                    &operation,
                    expected.id.as_str(),
                    serde_json::to_value(&startup).expect("a managed startup serializes"),
                    serde_json::to_value(
                        trogonai_harness_subagent::child_state::render_registry(&proof_registry)
                            .map_err(|_| E::InvalidRecord)?,
                    )
                    .expect("a rendered registry serializes"),
                );
                application_receipts::remember(&self.sessions, &root, receipt).await?;
                self.authority
                    .application(|app| app.startup(startup))
                    .map_err(|_| E::Unauthorized)?;
                let selected = expected.id.as_str().to_owned();
                self.authority.admit_managed(expected).map_err(|_| E::Unauthorized)?;
                Ok(selected)
            }
            K::Control => {
                let Call::Command(Command::Configure(configure)) = call else {
                    return Err(E::Unauthorized);
                };
                if configure.id != self.id || configure.id != child {
                    return Err(E::Unauthorized);
                }
                let record = control_store::Store::new(&mut self.capability, self.id.clone())
                    .load()
                    .await
                    .map_err(|_| E::InvalidRecord)?;
                if record.parent_id.as_ref() != Some(&root)
                    || record.state != trogonai_harness_subagent::lifecycle::State::Idle
                {
                    return Err(E::Unauthorized);
                }
                let mut configuration = record.configuration;
                if let Some(mode) = configure.permission_mode {
                    trogonai_harness_subagent::authority::admit_child_permission(observed.mode, Some(mode))
                        .map_err(|_| E::Unauthorized)?;
                    configuration.permission_mode = mode;
                }
                if let Some(name) = configure.name {
                    configuration.name = name;
                }
                if let Some(model) = configure.model {
                    configuration.model = Some(model);
                }
                if let Some(effort) = configure.effort {
                    configuration.effort = Some(effort);
                }
                if let Some(notifications) = configure.notifications {
                    configuration.notifications = notifications;
                }
                self.authority
                    .admit_control(child.clone(), configuration)
                    .map_err(|_| E::Unauthorized)?;
                Ok(child.as_str().to_owned())
            }
            K::Ledger => Err(E::Unauthorized),
        }
    }
}

impl NativeSessionBackend {
    pub(super) async fn application_offers(
        &self,
        scope: StoreScope,
    ) -> Result<Vec<trogonai_harness_subagent::communication::Approval>, session_store::SessionError> {
        let root = scope.authority.root().ok_or(session_store::SessionError::NotFound)?;
        self.authority_root(&scope, root.clone())
            .await
            .map_err(|_| session_store::SessionError::NotFound)?;
        let mut cursor = None;
        let mut offers = Vec::new();
        loop {
            let page = trogonai_harness_session::listing::list_workspace_page(
                self.sessions.session_store(),
                cursor.clone(),
                32,
                &self.sessions.host(),
            )
            .await
            .map_err(|_| session_store::SessionError::Unavailable)?;
            if page.skipped_invalid != 0 {
                return Err(session_store::SessionError::InvalidRecord);
            }
            for summary in &page.summaries {
                if self.authority_root(&scope, summary.id.clone()).await.ok().as_ref() != Some(&root) {
                    continue;
                }
                if let Some(bytes) = self
                    .authority_bytes(&summary.id, false)
                    .await
                    .map_err(|_| session_store::SessionError::Unavailable)?
                {
                    let ledger = trogonai_harness_subagent::communication_store::decode_transport(&bytes, &summary.id)
                        .map_err(|_| session_store::SessionError::InvalidRecord)?;
                    for approval in ledger.approvals() {
                        if approval.root_id == root && approval.status() == ApprovalStatus::Pending {
                            if offers.len() == 256 {
                                return Err(session_store::SessionError::TooLarge);
                            }
                            offers.push(approval.clone());
                        }
                    }
                }
            }
            if !page.has_more {
                break;
            }
            let last = page
                .summaries
                .last()
                .ok_or(session_store::SessionError::InvalidRecord)?;
            let next = trogonai_harness_session::store_types::ResumableSessionContinuation {
                updated_at_ms: last.updated_at_ms,
                id: last.id.clone(),
            };
            if cursor.as_ref() == Some(&next) {
                return Err(session_store::SessionError::InvalidRecord);
            }
            cursor = Some(next);
        }
        Ok(offers)
    }

    pub(super) async fn application_commit_answer(
        &self,
        scope: StoreScope,
        approval: trogonai_harness_subagent::communication::Approval,
        answer: trogonai_harness_permissions::PromptAnswer,
    ) -> Result<(), session_store::SessionError> {
        if scope.authority.root().as_ref() != Some(&approval.root_id) {
            return Err(session_store::SessionError::NotFound);
        }
        self.authority_root(&scope, approval.child_id.clone())
            .await
            .map_err(|_| session_store::SessionError::NotFound)?;
        let sessions = self.sessions.clone();
        tokio::task::spawn_blocking(move || {
            futures_executor::block_on(async move {
                let host = sessions.host();
                let mut cap = sessions
                    .session_store()
                    .open_subagent_control_read_only(&approval.child_id)
                    .await
                    .map_err(|_| session_store::SessionError::NotFound)?;
                let ledger =
                    trogonai_harness_subagent::communication_store::Store::new(&mut cap, approval.child_id.clone())
                        .load()
                        .await
                        .map_err(|_| session_store::SessionError::InvalidRecord)?;
                if ledger.approvals().iter().find(|held| held.id == approval.id) != Some(&approval)
                    || approval.status() != ApprovalStatus::Pending
                {
                    return Err(session_store::SessionError::NotFound);
                }
                let scheduler = trogonai_harness_subagent::scheduler_persistence::NativeSchedulerPersistence::new(
                    sessions.session_store(),
                );
                let response = ApprovalResponse {
                    request_id: approval.id,
                    child_id: approval.child_id,
                    decision: answer,
                    timestamp_ms: UnixMillis::from_system_time(host.clock.now())
                        .ok_or(session_store::SessionError::Unavailable)?,
                };
                trogonai_harness_subagent::approval_persistence::DurableRegistry::new(&scheduler, &host)
                    .prepare_application_response(&response, approval.identity_fingerprint)
                    .await
                    .map_err(|_| session_store::SessionError::Failed)
            })
        })
        .await
        .map_err(|_| session_store::SessionError::Unavailable)?
    }

    pub(super) async fn application_confirm_permission(
        &self,
        scope: StoreScope,
        id: SessionId,
        event: trogonai_harness_permissions::session_state::ConfirmedRuleEvent,
    ) -> Result<(), session_store::SessionError> {
        self.authority_root(&scope, id.clone())
            .await
            .map_err(|_| session_store::SessionError::NotFound)?;
        let sessions = self.sessions.clone();
        tokio::task::spawn_blocking(move || {
            futures_executor::block_on(async move {
                let held = sessions
                    .load_encoded(&id)
                    .await
                    .map_err(map_session_error)?
                    .ok_or(session_store::SessionError::NotFound)?;
                let mut state = trogonai_harness_session::durable_state_codec::decode_state(
                    std::str::from_utf8(&held.value).map_err(|_| session_store::SessionError::InvalidRecord)?,
                    Default::default(),
                )
                .map_err(|_| session_store::SessionError::InvalidRecord)?;
                state.permission_state = state
                    .permission_state
                    .apply(&event)
                    .applied()
                    .ok_or(session_store::SessionError::RevisionConflict)?;
                let mut bytes = String::new();
                trogonai_harness_session::durable_state_codec::encode_state(&mut bytes, &state)
                    .map_err(|_| session_store::SessionError::InvalidRecord)?;
                sessions
                    .commit_encoded(bytes.as_bytes(), Some(&held.revision))
                    .await
                    .map_err(map_session_error)?;
                Ok(())
            })
        })
        .await
        .map_err(|_| session_store::SessionError::Unavailable)?
    }
}
