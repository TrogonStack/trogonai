//! Deferred role requests remain separate from accepted Peer messages. The
//! authenticated sender must still have a live attachment at dispatch.
use super::super::{constants::PENDING_SCAN_LIMIT, coordination::now_ms};
use super::{Application, Binding, Code, Directory, Error, Host, ServiceFault, fault, peer, service_fault};
use trogon_peer::{AttachmentRef, ConnectorId, PeerId, PrivateRoleTarget, SealedContentRef, guard_live_attachment};
use trogon_peer_service::{ContentBinding, ContentOpen, PeerAccess, PeerOperation};
use trogon_team_nats::{PendingRoleKey, PendingRoleRequest, PendingRoleStatus, PendingRoleView};

fn unavailable() -> ServiceFault {
    fault(Error::Unavailable)
}

fn conflict() -> ServiceFault {
    service_fault(Code::ABORTED, "assignment key conflict")
}

pub(super) fn queue_key(host: &Host, sender: &Binding, id: &str) -> PendingRoleKey {
    PendingRoleKey {
        project_id: host.project.value.clone(),
        team_id: sender.team.clone(),
        sender_peer_id: sender.identity.peer_id().as_str().to_owned(),
        request_id: id.to_owned(),
    }
}

pub(super) fn matches_sender(request: &PendingRoleRequest, binding: &Binding) -> bool {
    request.agent_id == binding.agent
        && request.agent_revision == binding.revision
        && request.collaboration_ref == binding.collaboration.as_str()
}

fn selector(record: &PendingRoleRequest) -> peer::PrivateRoleTarget {
    peer::PrivateRoleTarget {
        role_id: Some(record.role_id.clone()),
        budget: Some(record.budget),
        required_capabilities: record.required_capabilities.clone(),
    }
}

fn content(sender: &Binding, request: &PendingRoleRequest) -> Result<ContentBinding, Error> {
    let reference = SealedContentRef::new(peer::ClaimCheck {
        storage_ref: peer::StorageLocator {
            value: Some(request.sealed_ref.clone()),
        }
        .into(),
        digest: peer::Digest {
            algorithm: Some("sha256".into()),
            value: Some(request.integrity_digest.clone()),
        }
        .into(),
    })
    .map_err(|_| Error::InvalidHistory)?;
    ContentBinding::from_port(
        sender.identity.owner().tenant().clone(),
        reference,
        request.size,
        request.semantic_fingerprint.clone(),
    )
    .map_err(|_| Error::InvalidHistory)
}

impl Host {
    // Admission and exclusive preparation protect the check against immediate
    // sends reusing the same key before a pending request becomes visible.
    pub(super) async fn defer_role(
        &self,
        sender: &Binding,
        application: &Application,
        key: &PendingRoleKey,
        request: &peer::SendRequest,
        target: &PrivateRoleTarget,
        queued: Option<PendingRoleView>,
    ) -> Result<peer::SendResponse, ServiceFault> {
        let seconds = request.queue_for_seconds.ok_or_else(conflict)?;
        let queue = &self.coordination.as_ref().ok_or_else(unavailable)?.pending;
        let owner = sender.identity.owner();
        let duration = u64::from(seconds) * 1000;
        let view = if let Some(existing) = queued {
            let saved = &existing.request;
            if request.private_role.as_option() != Some(&selector(saved)) {
                return Err(conflict());
            }
            // Compare the original bytes without creating orphaned vault entries on every poll.
            let access = PeerAccess::new(owner.clone(), sender.identity.peer_id().clone(), PeerOperation::Send);
            let opened = self
                .vault
                .open(&access, &content(sender, saved).map_err(fault)?)
                .await
                .map_err(|_| unavailable())?
                .ok_or_else(unavailable)?;
            if request.text.as_deref() != Some(opened.as_str()) {
                return Err(conflict());
            }
            existing
        } else {
            // The host must still be able to enumerate every retained entry
            // after a restart. Reject overflow before sealing any new bytes.
            if queue
                .list(&key.project_id, PENDING_SCAN_LIMIT)
                .await
                .map_err(|_| unavailable())?
                .len()
                >= PENDING_SCAN_LIMIT
            {
                return Err(service_fault(
                    Code::RESOURCE_EXHAUSTED,
                    "pending assignment capacity reached",
                ));
            }
            let binding = application
                .application()
                .seal_pending_role(owner, request)
                .await
                .map_err(|error| match error {
                    trogon_peer_service::PeerApplicationError::Input
                    | trogon_peer_service::PeerApplicationError::Value(_) => {
                        service_fault(Code::INVALID_ARGUMENT, "invalid private assignment")
                    }
                    trogon_peer_service::PeerApplicationError::Denied(_)
                    | trogon_peer_service::PeerApplicationError::Scope => fault(Error::Denied),
                    _ => unavailable(),
                })?;
            let sealed = binding.content();
            let now = now_ms().map_err(fault)?;
            let record = PendingRoleRequest {
                agent_id: sender.agent.clone(),
                agent_revision: sender.revision,
                collaboration_ref: sender.collaboration.as_str().to_owned(),
                role_id: target.role_id().to_owned(),
                budget: target.budget(),
                required_capabilities: target.required_capabilities().to_vec(),
                sealed_ref: sealed.reference().as_str().to_owned(),
                integrity_digest: sealed.reference().integrity_digest().to_vec(),
                semantic_fingerprint: sealed.semantic_fingerprint().to_vec(),
                size: sealed.size(),
                created_at_ms: now,
                expires_at_ms: now.checked_add(duration).ok_or_else(unavailable)?,
            };
            queue.enqueue(key, record).await.map_err(|_| unavailable())?
        };
        if view.status != PendingRoleStatus::Pending || now_ms().map_err(fault)? >= view.request.expires_at_ms {
            return Err(service_fault(Code::FAILED_PRECONDITION, "assignment no longer pending"));
        }
        Ok(peer::SendResponse {
            queued_until_ms: Some(view.request.expires_at_ms),
            ..Default::default()
        })
    }

    pub(in crate::handoff) async fn reconcile_roles(&self, directory: &Directory) -> Result<(), Error> {
        let Some(coordination) = &self.coordination else {
            return Ok(());
        };
        // Always enumerate the authorized Project listing. Overflow stays fail-closed.
        let keys = coordination
            .pending
            .list(&self.project.value, PENDING_SCAN_LIMIT)
            .await
            .map_err(|_| Error::Unavailable)?;
        let selected = coordination
            .pending_scheduler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .select(&keys);
        let mut result = Ok(());
        for key in selected {
            let _admission = coordination.admission.lock().await;
            let view = match coordination.pending.get(&key).await {
                Ok(Some(view)) => view,
                // Absent, unreadable, and uncertain records stay eligible; never hint them.
                Ok(None) => {
                    result = Err(Error::InvalidHistory);
                    continue;
                }
                Err(_) => {
                    result = Err(Error::Unavailable);
                    continue;
                }
            };
            match view.status {
                PendingRoleStatus::Accepted(_) | PendingRoleStatus::Expired => {
                    coordination
                        .pending_scheduler
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remember_terminal(&key);
                    continue;
                }
                PendingRoleStatus::Pending => {}
            }
            if let Err(error) = self.dispatch_pending(directory, &key, &view).await {
                result = Err(error);
            }
        }
        result
    }
}

// The caller holds claim admission. On recovery the sender outbox wins over
// the queue even if the final queue write was lost and the deadline passed.
impl Host {
    async fn dispatch_pending(
        &self,
        directory: &Directory,
        key: &PendingRoleKey,
        view: &PendingRoleView,
    ) -> Result<(), Error> {
        let coordination = self.coordination.as_ref().ok_or(Error::Unavailable)?;
        let queue = &coordination.pending;
        let request = &view.request;
        let member = directory.target(&key.sender_peer_id);
        // Read the current history under admission. A directory snapshot taken
        // at the start of the scheduler tick can predate a successful send.
        let peer_id = PeerId::parse(&key.sender_peer_id).map_err(|_| Error::InvalidHistory)?;
        let history = self.store.history(&peer_id).await.map_err(|_| Error::Unavailable)?;
        if let Some(entry) = history
            .state()
            .outbox
            .iter()
            .find(|entry| entry.idempotency_key.as_deref() == Some(key.request_id.as_str()))
        {
            if entry.private_role.as_option() != Some(&selector(request)) {
                return Err(Error::InvalidHistory);
            }
            let message_id = entry.message.message_id.as_deref().ok_or(Error::InvalidHistory)?;
            queue
                .accept(key, view.revision, message_id)
                .await
                .map_err(|_| Error::Unavailable)?;
            return Ok(());
        }
        let now = now_ms()?;
        if now >= request.expires_at_ms || view.exhausted() {
            queue
                .expire(key, view.revision, now)
                .await
                .map_err(|_| Error::Unavailable)?;
            return Ok(());
        }
        // Older hosts could enqueue keys now reserved for immediate cycle reviews.
        if key.request_id.starts_with(super::super::constants::REVIEW_PREFIX) || now < view.next_attempt_ms {
            return Ok(());
        }
        let Some(member) = member else {
            return Ok(());
        };
        if member.binding.team != key.team_id || !matches_sender(request, &member.binding) {
            return Ok(());
        }
        let sender = &member.binding;
        let owner = sender.identity.owner();
        let Some(reference) = history.state().attachment.attachment_ref.as_option() else {
            return Ok(());
        };
        let attachment = AttachmentRef::new(
            peer_id,
            ConnectorId::new(reference.connector_id.as_deref().ok_or(Error::InvalidHistory)?)
                .map_err(|_| Error::InvalidHistory)?,
            reference.generation.ok_or(Error::InvalidHistory)?,
        )
        .map_err(|_| Error::InvalidHistory)?;
        if guard_live_attachment(history.state(), owner, &attachment, chrono::Utc::now()).is_err() {
            return Ok(());
        }
        let target = PrivateRoleTarget::try_from(selector(request)).map_err(|_| Error::InvalidHistory)?;
        let attempt = queue
            .attempt(key, view.revision, now)
            .await
            .map_err(|_| Error::Unavailable)?;
        let candidates = self.direct_directory(sender).await?;
        let selected = match self.select_private_recipient(sender, &candidates, &target, None).await {
            Ok(value) => value,
            Err(Error::NotFound) => return Ok(()),
            Err(error) => return Err(error),
        };
        let _gate = self.preparation.write().await;
        let (current, fresh, application) = self.permit(owner).await.map_err(|_| Error::Denied)?;
        if current != *sender {
            return Err(Error::Denied);
        }
        selected.recheck(coordination, &fresh, &target).await?;
        if now_ms()? >= request.expires_at_ms {
            return Ok(());
        }
        let command = peer::SendRequest {
            attachment_ref: reference.clone().into(),
            idempotency_key: Some(key.request_id.clone()),
            private_role: selector(request).into(),
            ..Default::default()
        };
        let accepted = application
            .application()
            .send_sealed_to_role(
                owner,
                command,
                selected.id,
                content(sender, request)?,
                request.expires_at_ms,
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        let id = accepted.message.message_id.as_deref().ok_or(Error::InvalidHistory)?;
        queue
            .accept(key, attempt.revision, id)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(())
    }
}
