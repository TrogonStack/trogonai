use super::*;
use serde::{Deserialize, Serialize};
use trogonai_harness_core::app_submission_composition::SubmissionCompositionApplication;
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};

mod constants;

use constants::{MAX_QUEUE_BYTES, MAX_QUEUE_ENTRIES};

fn wait_for_queue_io<F>(future: F) -> F::Output
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    // Submission callbacks are synchronous, including when the UI executor
    // invokes them. A joined thread keeps durable writes outside that executor.
    std::thread::scope(|scope| {
        scope
            .spawn(move || futures_executor::block_on(future))
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
struct DurableTurnId(u64);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Pending,
    Running,
    Interrupted,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SkillInput {
    start: usize,
    end: usize,
    name: String,
    path: PathBuf,
    owns_trailing_separator: bool,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum InputKind {
    Prompt,
    TerminalCommand,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: DurableTurnId,
    phase: Phase,
    kind: InputKind,
    input: trogonai_harness_types::UserTurn,
    skills: Vec<SkillInput>,
    #[serde(skip)]
    live_turn: Option<trogonai_harness_types::TurnId>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    next_id: u64,
    records: Vec<Record>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            version: 1,
            next_id: 1,
            records: Vec::new(),
        }
    }
}

struct AcceptedOwner {
    session: SessionId,
    writer: Option<trogonai_harness_session::log::SessionWriterLease>,
}

impl AcceptedOwner {
    fn matches(&self, queue: &NativeTurnQueue) -> bool {
        Some(&self.session) == queue.session.as_ref()
            && self
                .writer
                .as_ref()
                .zip(queue.writer_lease.as_ref())
                .is_some_and(|(admitted, current)| admitted.same_generation(current))
    }
}

struct SavedQueueReview {
    owner: AcceptedOwner,
    records: Vec<Record>,
}

pub(super) struct ReviewedInput<'owner> {
    id: DurableTurnId,
    owner: &'owner AcceptedOwner,
}

#[derive(Debug, thiserror::Error)]
enum SavedSkillRefusalError {
    #[error("saved skill is no longer available")]
    Unavailable,
    #[error("saved skill span is no longer valid")]
    InvalidSpan,
}

#[derive(Default)]
pub(super) struct NativeTurnQueue {
    require_session: bool,
    session: Option<SessionId>,
    capability: Option<SessionChildCapability>,
    writer_lease: Option<trogonai_harness_session::log::SessionWriterLease>,
    document: Document,
    failed: Option<String>,
    accepted_sessions: std::collections::HashMap<trogonai_harness_types::TurnId, AcceptedOwner>,
    admitted_epochs: std::collections::HashMap<trogonai_harness_types::TurnId, u64>,
    committed: Vec<trogonai_harness_types::TurnId>,
}

impl NativeTurnQueue {
    pub(super) fn required() -> Self {
        Self {
            require_session: true,
            ..Self::default()
        }
    }

    fn persist(&mut self, candidate: Document) -> Result<(), String> {
        let bytes = serde_json::to_vec(&candidate).map_err(|error| error.to_string())?;
        if candidate.records.len() > MAX_QUEUE_ENTRIES || bytes.len() > MAX_QUEUE_BYTES {
            return Err("saved turn queue is full; review /queue before submitting more work".into());
        }
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let capability = self
            .capability
            .as_mut()
            .ok_or("saved turn queue has no session owner")?;
        if let Err(error) =
            wait_for_queue_io(capability.atomic_replace(ManagedChildKind::TurnQueue, &queue_name()?, &bytes))
        {
            let error = format!("turn queue was not durably confirmed: {error}; restart to review /queue");
            self.failed = Some(error.clone());
            return Err(error);
        }
        self.document = candidate;
        Ok(())
    }

    fn load(&mut self, session: SessionId, mut capability: SessionChildCapability) -> Result<(), String> {
        let mut document =
            match wait_for_queue_io(capability.open_file_read_only(ManagedChildKind::TurnQueue, &queue_name()?)) {
                Ok(file) => {
                    let bytes =
                        wait_for_queue_io(file.read_to_end(MAX_QUEUE_BYTES)).map_err(|error| error.to_string())?;
                    serde_json::from_slice::<Document>(&bytes)
                        .map_err(|error| format!("invalid saved turn queue: {error}"))?
                }
                Err(ChildStoreError::NotFound) => Document::default(),
                Err(error) => return Err(format!("cannot open saved turn queue: {error}")),
            };
        validate(&document)?;
        let mut changed = false;
        for record in &mut document.records {
            if record.phase == Phase::Running {
                record.phase = Phase::Interrupted;
                changed = true;
            }
        }
        self.admitted_epochs.clear();
        for admitted in self.accepted_sessions.values_mut() {
            admitted.writer = None;
        }
        self.session = Some(session);
        self.capability = Some(capability);
        self.failed = None;
        self.document = document.clone();
        if changed {
            self.persist(document)?;
        }
        Ok(())
    }
}

fn queue_name() -> Result<ManagedName, String> {
    ManagedName::new("turns.json").map_err(|error| error.to_string())
}

fn validate(document: &Document) -> Result<(), String> {
    if document.version != 1 || document.next_id == 0 || document.records.len() > MAX_QUEUE_ENTRIES {
        return Err("unsupported or oversized saved turn queue".into());
    }
    let mut ids = BTreeSet::new();
    for record in &document.records {
        if record.id.0 == 0 || record.id.0 >= document.next_id || !ids.insert(record.id.0) {
            return Err("invalid saved turn identity".into());
        }
        if (record.input.text.is_empty() && record.input.images.is_empty()) || record.input.work_id.is_some() {
            return Err("invalid saved native input".into());
        }
        for skill in &record.skills {
            if skill.start > skill.end || record.input.text.get(skill.start..skill.end).is_none() {
                return Err("invalid saved skill span".into());
            }
        }
    }
    Ok(())
}

fn restored_skill_spans(
    record: &Record,
    skills: &trogonai_harness_skills::runtime::SkillRuntime,
) -> Result<Vec<PendingSkillDisplaySpan>, SavedSkillRefusalError> {
    record
        .skills
        .iter()
        .map(|saved| {
            let trogonai_harness_skills::skill::SkillResolution::Found(skill) =
                trogonai_harness_skills::skill::resolve_skill(skills.skills(), &saved.name, Some(&saved.path))
            else {
                return Err(SavedSkillRefusalError::Unavailable);
            };
            Ok(PendingSkillDisplaySpan {
                span: trogonai_harness_types::Span::new(saved.start, saved.end)
                    .ok_or(SavedSkillRefusalError::InvalidSpan)?,
                name: saved.name.clone(),
                path: saved.path.clone(),
                display_source: trogonai_harness_skills::skill::display_source(skills.skills(), skill),
                owns_trailing_separator: saved.owns_trailing_separator,
            })
        })
        .collect()
}

impl NativeAppRuntimeComposition<'_> {
    fn with_durable_queue<T>(
        &self,
        action: impl FnOnce(&mut NativeTurnQueue) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        self.owned_turn_runtime().with_durable_queue(action)
    }

    pub(super) fn restore_durable_queue(&self) -> Result<(), String> {
        self.durable_queue
            .lock()
            .map_err(|_| "turn queue lock poisoned")?
            .session = None;
        self.with_durable_queue(|_| Ok(()))?;
        Ok(())
    }

    pub(super) fn enqueue_durable_prompt(
        &self,
        prompt: QueuedPrompt,
        restored: Option<ReviewedInput<'_>>,
    ) -> Result<(), String> {
        self.enqueue_durable_input(prompt, restored, InputKind::Prompt)
    }

    pub(super) fn enqueue_durable_input(
        &self,
        mut prompt: QueuedPrompt,
        restored: Option<ReviewedInput<'_>>,
        kind: InputKind,
    ) -> Result<(), String> {
        if prompt.turn_id.get() == 0 {
            prompt.turn_id = trogonai_harness_types::TurnId::new(self.tracer.next_turn().get());
        }
        let turn_id = prompt.turn_id;
        let generation = self.publication_generation.load(Ordering::SeqCst);
        self.with_durable_queue(|queue| {
            let mut candidate = queue.document.clone();
            if let Some(restored) = restored {
                if !restored.owner.matches(queue) {
                    return Err("saved turn queue changed during review; reopen /queue".into());
                }
                let record = candidate
                    .records
                    .iter_mut()
                    .find(|record| {
                        record.id == restored.id && record.phase == Phase::Pending && record.live_turn.is_none()
                    })
                    .ok_or("saved turn is no longer pending")?;
                record.live_turn = Some(turn_id);
            } else if prompt.recovery.is_none() {
                let id = DurableTurnId(candidate.next_id);
                candidate.next_id = candidate
                    .next_id
                    .checked_add(1)
                    .ok_or("saved turn identity exhausted")?;
                candidate.records.push(Record {
                    id,
                    phase: if kind == InputKind::TerminalCommand {
                        Phase::Interrupted
                    } else {
                        Phase::Pending
                    },
                    kind,
                    input: prompt.user_turn(),
                    live_turn: Some(turn_id),
                    skills: prompt
                        .skill_display_spans
                        .iter()
                        .map(|skill| SkillInput {
                            start: skill.span.start(),
                            end: skill.span.end(),
                            name: skill.binding.name.as_str().into(),
                            path: skill.binding.path.clone(),
                            owns_trailing_separator: skill.owns_trailing_separator,
                        })
                        .collect(),
                });
            }
            queue.persist(candidate)?;
            queue.accepted_sessions.insert(
                turn_id,
                AcceptedOwner {
                    session: queue
                        .session
                        .clone()
                        .ok_or("saved turn queue has no session identity")?,
                    writer: queue.writer_lease.clone(),
                },
            );
            Ok(())
        })?;
        let admitted = {
            let mut queue = self.durable_queue.lock().map_err(|_| "turn queue lock poisoned")?;
            let publication = self.publication.lock().map_err(|_| "publication lock poisoned")?;
            if *publication || self.publication_generation.load(Ordering::SeqCst) != generation {
                return Err("queued input was revoked during admission".into());
            }
            queue.admitted_epochs.insert(turn_id, generation);
            let result = self
                .worker
                .lock()
                .map_err(|_| "worker runtime lock poisoned")?
                .enqueue_prompt(prompt, &self.tracer);
            if result.is_err() {
                queue.admitted_epochs.remove(&turn_id);
            }
            result
        };
        if let Err(error) = admitted {
            self.durable_prompt_finished(turn_id, true)?;
            return Err(error.to_string());
        }
        self.worker_cv.notify_one();
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn durable_prompt_started(&self, turn: trogonai_harness_types::TurnId) -> Result<(), String> {
        self.owned_turn_runtime().durable_prompt_started(turn)
    }

    pub(super) fn durable_prompt_finished(
        &self,
        turn: trogonai_harness_types::TurnId,
        succeeded: bool,
    ) -> Result<(), String> {
        self.durable_queue
            .lock()
            .map_err(|_| "turn queue lock poisoned")?
            .admitted_epochs
            .remove(&turn);
        self.owned_turn_runtime().durable_prompt_finished(turn, succeeded)
    }

    pub(super) fn has_interrupted_durable_input(&self) -> Result<bool, String> {
        Ok(self
            .with_durable_queue(|queue| {
                Ok(queue
                    .document
                    .records
                    .iter()
                    .any(|record| record.phase == Phase::Interrupted))
            })?
            .unwrap_or(false))
    }

    pub(super) fn confirm_queue_history_commit(
        &self,
        session: &SessionId,
        turn_id: trogonai_harness_types::TurnId,
    ) -> Result<(), String> {
        let mut queue = self.durable_queue.lock().map_err(|_| "turn queue lock poisoned")?;
        if queue
            .accepted_sessions
            .get(&turn_id)
            .is_some_and(|owner| &owner.session == session && owner.matches(&queue))
        {
            queue.committed.push(turn_id);
        }
        Ok(())
    }

    pub(super) fn flush_durable_queue_commits(&self) -> Result<(), String> {
        let committed = std::mem::take(
            &mut self
                .durable_queue
                .lock()
                .map_err(|_| "turn queue lock poisoned")?
                .committed,
        );
        for turn_id in committed {
            self.durable_prompt_finished(turn_id, true)?;
        }
        Ok(())
    }

    pub(super) fn handle_durable_queue(&self, command: &str) -> Result<(), String> {
        let review = self.with_durable_queue(|queue| {
            Ok(SavedQueueReview {
                owner: AcceptedOwner {
                    session: queue
                        .session
                        .clone()
                        .ok_or("saved turn queue has no session identity")?,
                    writer: queue.writer_lease.clone(),
                },
                records: queue.document.records.clone(),
            })
        })?;
        let records = review.as_ref().map_or(&[][..], |review| review.records.as_slice());
        match command {
            "" => {
                let mut body = String::from("Saved turn queue\n");
                for record in records {
                    let phase = match record.phase {
                        Phase::Pending => "pending",
                        Phase::Running => "running",
                        Phase::Interrupted => "interrupted (review and resubmit manually)",
                    };
                    body.push_str(&format!("{} {phase}: {}\n", record.id.0, record.input.text));
                }
                body.push_str("/queue resume admits pending inputs with current permissions; /queue discard clears saved review items.");
                trogonai_harness_core::app::AppRuntimeComposition::write_domain_notice(
                    self,
                    SemanticNotice::new("queue", trogonai_harness_types::NoticeTone::Neutral, body),
                    true,
                )?;
            }
            "resume" => {
                let Some(review) = &review else {
                    return Ok(());
                };
                for record in records.iter().filter(|record| {
                    record.phase == Phase::Pending && record.kind == InputKind::Prompt && record.live_turn.is_none()
                }) {
                    let skill_spans = {
                        let skills = self.skills.lock().map_err(|_| "skills lock poisoned")?;
                        restored_skill_spans(record, &skills)
                    };
                    let skill_spans = match skill_spans {
                        Ok(spans) => spans,
                        Err(reason) => {
                            self.quarantine_restored_input(record.id, &review.owner)?;
                            trogonai_harness_core::app::AppRuntimeComposition::write_domain_notice(
                                self,
                                SemanticNotice::new(
                                    "queue",
                                    trogonai_harness_types::NoticeTone::Warning,
                                    format!("Saved input {} requires manual review: {reason}.", record.id.0),
                                ),
                                true,
                            )?;
                            continue;
                        }
                    };
                    let mut effects = NativeSubmissionEffects { runtime: self };
                    let prompt = effects.snapshot_prompt(
                        &record.input.text,
                        &skill_spans,
                        None,
                        &record.input.images,
                        trogonai_harness_types::TurnId::new(0),
                        false,
                    )?;
                    self.enqueue_durable_prompt(
                        prompt,
                        Some(ReviewedInput {
                            id: record.id,
                            owner: &review.owner,
                        }),
                    )?;
                }
            }
            "discard" => {
                self.with_durable_queue(|queue| {
                    let mut candidate = queue.document.clone();
                    candidate.records.retain(|record| record.live_turn.is_some());
                    queue.persist(candidate)
                })?;
            }
            _ => return Err("usage: /queue [resume|discard]".into()),
        }
        Ok(())
    }

    fn quarantine_restored_input(&self, id: DurableTurnId, owner: &AcceptedOwner) -> Result<(), String> {
        self.with_durable_queue(|queue| {
            if !owner.matches(queue) {
                return Err("saved turn queue changed during review; reopen /queue".into());
            }
            let mut candidate = queue.document.clone();
            let record = candidate
                .records
                .iter_mut()
                .find(|record| record.id == id && record.phase == Phase::Pending && record.live_turn.is_none())
                .ok_or("saved turn is no longer pending")?;
            record.phase = Phase::Interrupted;
            queue.persist(candidate)
        })?
        .ok_or_else(|| "saved turn queue requires its review owner".into())
    }
}

#[cfg(test)]
mod tests;

impl super::owned_turn_runtime::NativeTurnRuntime {
    pub(super) fn with_durable_queue<T>(
        &self,
        action: impl FnOnce(&mut NativeTurnQueue) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let mut queue = self.durable_queue.lock().map_err(|_| "turn queue lock poisoned")?;
        let mut slot = self.writable.lock().map_err(|_| "writable session lock poisoned")?;
        let mut persistence = self
            .session_persistence
            .lock()
            .map_err(|_| "session persistence lock poisoned")?;
        let Some(writable) = slot.as_mut().or_else(|| persistence.writable_mut()) else {
            let lease = queue.writer_lease.clone();
            drop(persistence);
            drop(slot);
            return match lease {
                Some(lease) => lease
                    .with_writer(|| {
                        if let Some(error) = &queue.failed {
                            return Err(error.clone());
                        }
                        action(&mut queue)
                    })
                    .ok_or_else(|| "saved turn queue writer generation was released".to_owned())?
                    .map(Some),
                None if queue.require_session => Err("saved turn queue requires the current session writer".into()),
                None => Ok(None),
            };
        };
        wait_for_queue_io(writable.confirm_writer()).map_err(|error| error.to_string())?;
        let id = writable.active_id().clone();
        let capability = writable
            .child_capability()
            .map_err(|error| error.to_string())?
            .duplicate();
        let lease = writable
            .log()
            .writer_lease()
            .ok_or("saved turn queue writer was parked")?;
        lease
            .with_writer(|| {
                let generation_changed = queue
                    .writer_lease
                    .as_ref()
                    .is_none_or(|previous| !previous.same_generation(&lease));
                if queue.session.as_ref() != Some(&id) || generation_changed {
                    queue.load(id, capability)?;
                } else {
                    queue.capability = Some(capability);
                }
                queue.writer_lease = Some(lease.clone());
                if let Some(error) = &queue.failed {
                    return Err(error.clone());
                }
                action(&mut queue)
            })
            .ok_or_else(|| "saved turn queue writer generation was released".to_owned())?
            .map(Some)
    }
    #[cfg(test)]
    pub(super) fn durable_prompt_started(&self, turn: trogonai_harness_types::TurnId) -> Result<(), String> {
        self.durable_prompt_started_at(turn, self.publication_generation.load(Ordering::SeqCst))
    }

    pub(super) fn durable_prompt_started_at(
        &self,
        turn: trogonai_harness_types::TurnId,
        generation: u64,
    ) -> Result<(), String> {
        self.with_durable_queue(|queue| {
            let gate = self.publication.lock().map_err(|_| "publication lock poisoned")?;
            if *gate || self.publication_generation.load(Ordering::SeqCst) != generation { return Ok(()); }
            drop(gate);
            if let Some(admitted) = queue.accepted_sessions.get(&turn)
                && !admitted.matches(queue) {
                queue.accepted_sessions.remove(&turn);
                return Err("queued input belongs to a different session or writer generation; resume that session to review /queue".into());
            }
            let mut candidate = queue.document.clone();
            if let Some(record) = candidate.records.iter_mut().find(|record| record.live_turn == Some(turn)) {
                record.phase = Phase::Running;
                queue.persist(candidate)?;
            }
            Ok(())
        })?;
        Ok(())
    }
    pub(super) fn durable_prompt_finished(
        &self,
        turn: trogonai_harness_types::TurnId,
        succeeded: bool,
    ) -> Result<(), String> {
        self.durable_prompt_finished_at(turn, succeeded, self.publication_generation.load(Ordering::SeqCst))
    }

    pub(super) fn durable_prompt_finished_at(
        &self,
        turn: trogonai_harness_types::TurnId,
        succeeded: bool,
        generation: u64,
    ) -> Result<(), String> {
        self.with_durable_queue(|queue| {
            let gate = self.publication.lock().map_err(|_| "publication lock poisoned")?;
            if *gate || self.publication_generation.load(Ordering::SeqCst) != generation {
                return Ok(());
            }
            if queue
                .accepted_sessions
                .get(&turn)
                .is_some_and(|owner| !owner.matches(queue))
            {
                return Err("completed input belongs to a different session writer generation".into());
            }
            // Admission occurs under the same boundary as revocation. The outer
            // with_writer permit holds this exact writer acquisition through IO.
            drop(gate);
            queue.accepted_sessions.remove(&turn);
            let mut candidate = queue.document.clone();
            if succeeded {
                candidate.records.retain(|record| record.live_turn != Some(turn));
            } else if let Some(record) = candidate
                .records
                .iter_mut()
                .find(|record| record.live_turn == Some(turn))
            {
                record.phase = Phase::Interrupted;
                record.live_turn = None;
            }
            queue.persist(candidate)
        })?;
        Ok(())
    }
}

impl super::owned_turn_runtime::NativeTurnRuntime {
    pub(super) fn finish_confirmed_history(
        &self,
        session: &SessionId,
        turn: trogonai_harness_types::TurnId,
    ) -> Result<(), String> {
        self.with_durable_queue(|queue| {
            if !queue
                .accepted_sessions
                .get(&turn)
                .is_some_and(|owner| &owner.session == session && owner.matches(queue))
            {
                return Ok(());
            }
            let mut candidate = queue.document.clone();
            candidate.records.retain(|record| record.live_turn != Some(turn));
            queue.persist(candidate)?;
            queue.accepted_sessions.remove(&turn);
            Ok(())
        })?;
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct AcceptedCompletionOwner {
    session: SessionId,
    writer: trogonai_harness_session::log::SessionWriterLease,
}

impl AcceptedCompletionOwner {
    pub(super) fn matches(&self, writable: &trogonai_harness_session::NativeWritableSession) -> bool {
        &self.session == writable.active_id()
            && writable
                .log()
                .writer_lease()
                .is_some_and(|writer| self.writer.same_generation(&writer))
    }
}

impl super::owned_turn_runtime::NativeTurnRuntime {
    pub(super) fn accepted_completion_owner(
        &self,
        turn: trogonai_harness_types::TurnId,
    ) -> Result<Option<AcceptedCompletionOwner>, String> {
        let queue = self.durable_queue.lock().map_err(|_| "turn queue lock poisoned")?;
        Ok(queue.accepted_sessions.get(&turn).and_then(|owner| {
            owner
                .matches(&queue)
                .then(|| {
                    owner.writer.clone().map(|writer| AcceptedCompletionOwner {
                        session: owner.session.clone(),
                        writer,
                    })
                })
                .flatten()
        }))
    }
}

#[cfg(test)]
impl NativeAppRuntimeComposition<'_> {
    pub(super) fn readback_saved_queue(&self) -> Result<Vec<(String, bool)>, String> {
        let (session, capability) = {
            let queue = self.durable_queue.lock().map_err(|_| "turn queue lock poisoned")?;
            (
                queue.session.clone().ok_or("no saved session")?,
                queue.capability.as_ref().ok_or("no saved capability")?.duplicate(),
            )
        };
        let mut capability = capability;
        let file = wait_for_queue_io(capability.open_file_read_only(ManagedChildKind::TurnQueue, &queue_name()?))
            .map_err(|error| error.to_string())?;
        let bytes = wait_for_queue_io(file.read_to_end(MAX_QUEUE_BYTES)).map_err(|error| error.to_string())?;
        let document: Document = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        validate(&document)?;
        let _session = session;
        Ok(document
            .records
            .into_iter()
            .map(|record| (record.input.text, record.phase == Phase::Interrupted))
            .collect())
    }
}

impl super::owned_turn_runtime::NativeTurnRuntime {
    pub(super) fn take_admitted_prompt_epoch(&self, turn: trogonai_harness_types::TurnId) -> Result<u64, String> {
        self.durable_queue
            .lock()
            .map_err(|_| "turn queue lock poisoned")?
            .admitted_epochs
            .remove(&turn)
            .ok_or_else(|| "queued input belongs to a different session or has no admission authority".to_owned())
    }
}

impl super::owned_turn_runtime::NativeTurnRuntime {
    pub(super) fn discard_pending_authorities(&self) {
        self.durable_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admitted_epochs
            .clear();
    }
}
