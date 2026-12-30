use super::*;

/// Minimal lifecycle phase under authenticated history and live plan admission.
/// A recorded Ready fact is not permission to run. Inspection grants no
/// authority to end an attempt without an independent exit approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionInspectionState {
    /// Session exists with no current or retired attempt in view.
    NoActiveAttempt,
    /// An `ExecutionAttemptStarted` fact is current and Ready is absent.
    Started,
    /// Ready is recorded for the current attempt. Not a grant to run.
    ReadyFactRecorded,
    /// The latest attempt has ended and no successor is active.
    Retired,
    /// A Session terminal fact has been recorded.
    Terminal,
}

/// Read-only snapshot of supervised execution state. Omits prompts, checkout,
/// evidence locators, plan bytes and other secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInspection {
    state: SessionInspectionState,
    position: StreamPosition,
    attempt_id: Option<String>,
    attempt_number: Option<u64>,
    start_digest: Option<[u8; 32]>,
}

impl SessionInspection {
    pub fn state(&self) -> SessionInspectionState {
        self.state
    }

    pub fn position(&self) -> StreamPosition {
        self.position
    }

    pub fn attempt_id(&self) -> Option<&str> {
        self.attempt_id.as_deref()
    }

    pub fn attempt_number(&self) -> Option<u64> {
        self.attempt_number
    }

    /// SHA-256 of the original authenticated `ExecutionAttemptStarted` plaintext.
    pub fn start_digest(&self) -> Option<&[u8; 32]> {
        self.start_digest.as_ref()
    }
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey>,
    A: ReadyPlanAuthority,
    C: SessionFactCodec,
{
    /// Inspect current supervised execution under live source and plan leases.
    /// The caller supplies the exact Session key and an independently approved
    /// plan digest. A retained Ready fact is reported without granting run or
    /// exit authority. Returns `None` when the Session is absent, the plan
    /// digest does not match, or the head changes before reconfirmation.
    pub async fn inspect_session(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        plan_digest: &wire::Digest,
    ) -> Result<Option<SessionInspection>, SessionError> {
        self.inspect_history(caller, key, plan_digest, |_, history| {
            Ok(SessionInspection::from_history(history))
        })
        .await
    }

    /// Sum the first matching completed or failed charge for each assistant
    /// message under the same source and plan leases as Session inspection.
    /// No prompt, rate identifier or provider metadata is returned.
    /// Returns `None` when the Session is absent, the plan digest does not
    /// match, or the head changes before reconfirmation.
    pub async fn inspect_spend(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        plan_digest: &wire::Digest,
    ) -> Result<Option<SessionSpend>, SessionError> {
        self.inspect_history(caller, key, plan_digest, SessionSpend::from_history)
            .await
    }

    /// Read a sender and recipient in argument order, releasing both observations
    /// together. Each distinct Session requires independent source and plan access
    /// for the same caller. Supply each Session's own runtime because its plan
    /// owner and codec may be scoped to that key. The caller must verify the
    /// handoff relationship and account before inspecting the pair.
    ///
    /// A missing history, digest mismatch or changed head yields no pair. Both
    /// leases for each Session must survive the read, including the final head
    /// checks. Each position identifies a separate observation.
    pub async fn inspect_spend_pair(
        &self,
        caller: &SubjectPrincipal,
        first: (&SessionKey, &wire::Digest),
        other: &Self,
        second: (&SessionKey, &wire::Digest),
    ) -> Result<Option<[SessionSpend; 2]>, SessionError> {
        let (first_key, first_digest) = first;
        let (second_key, second_digest) = second;
        if first_key == second_key {
            return Err(SessionError::InvalidKey);
        }
        let wire = Wire::new()?;
        let Some((left, left_plan)) = self
            .authorize_inspection(caller, first_key, first_digest, &wire)
            .await?
        else {
            return Ok(None);
        };
        let Some((right, right_plan)) = guarded(
            &[&left.source, &left_plan],
            left.deadline,
            other.authorize_inspection(caller, second_key, second_digest, &wire),
        )
        .await?
        else {
            return Ok(None);
        };
        let leases = [&left.source, &left_plan, &right.source, &right_plan];
        guarded(&leases, left.deadline.min(right.deadline), async {
            let sender = SessionSpend::from_history(&wire, &left.history);
            let recipient = SessionSpend::from_history(&wire, &right.history);
            for (runtime, key, authorized, plan) in [
                (self, first_key, &left, &left_plan),
                (other, second_key, &right, &right_plan),
            ] {
                if runtime.confirm_history_head(key, authorized, plan).await? != Some(authorized.history.position) {
                    return Ok(None);
                }
            }
            Ok(Some([sender?, recipient?]))
        })
        .await
    }

    async fn authorize_inspection(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        plan_digest: &wire::Digest,
        wire: &Wire,
    ) -> Result<Option<(AuthorizedHistory<A::Lease>, A::Lease)>, SessionError> {
        let Some(authorized) = self
            .read_authorized_history(caller, key, wire)
            .await?
            .filter(|state| state.history.started.value.execution_plan.plan_digest.as_option() == Some(plan_digest))
        else {
            return Ok(None);
        };
        let (_identity, plan_lease) = self.admit_ready_plan(caller, key, &authorized).await?;
        Ok(Some((authorized, plan_lease)))
    }

    async fn inspect_history<T>(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        plan_digest: &wire::Digest,
        project: impl FnOnce(&Wire, &History) -> Result<T, SessionError>,
    ) -> Result<Option<T>, SessionError> {
        let wire = Wire::new()?;
        let Some((authorized, plan_lease)) = self.authorize_inspection(caller, key, plan_digest, &wire).await? else {
            return Ok(None);
        };
        let result = project(&wire, &authorized.history);
        if self.confirm_history_head(key, &authorized, &plan_lease).await? != Some(authorized.history.position) {
            return Ok(None);
        }
        result.map(Some)
    }
}

impl SessionInspection {
    fn from_history(history: &History) -> Self {
        let state = if history.terminal {
            SessionInspectionState::Terminal
        } else if history.ready.is_some() {
            SessionInspectionState::ReadyFactRecorded
        } else if history.attempt.is_some() {
            SessionInspectionState::Started
        } else if history.retired.is_some() {
            SessionInspectionState::Retired
        } else {
            SessionInspectionState::NoActiveAttempt
        };
        let (attempt_id, attempt_number, start_digest) = match history.end_source() {
            Some(attempt) => (
                Some(attempt.started.execution_attempt_id.clone()),
                Some(attempt.started.attempt_number),
                Some(Sha256::digest(attempt.original_started).into()),
            ),
            None => (None, None, None),
        };
        Self {
            state,
            position: history.position,
            attempt_id,
            attempt_number,
            start_digest,
        }
    }
}
