//! Caller-driven component residency with statically dispatched host policy.

use std::future::Future;

/// Resources this owner may release after successful durable suspension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepDepth {
    /// Release the live runtime while retaining its compiled code.
    Light,
    /// Also release this owner's compiled-code handles.
    Deep,
}

/// A policy recommendation, separate from lifecycle admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResidencyDecision {
    /// Leave the current ownership state unchanged.
    KeepResident,
    /// Request admitted suspension at the selected depth.
    Suspend(SleepDepth),
}

/// The resource state currently owned by the outer host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResidencyState {
    /// A live runtime and compiled code are retained.
    Resident,
    /// A durable suspension record and compiled code are retained.
    LightSleep,
    /// Only the durable suspension record is retained.
    DeepSleep,
}

/// Host-defined policy with no required allocation or virtual dispatch.
pub trait ResidencyPolicy {
    /// Typed facts supplied by the embedding host.
    type Context: ?Sized;

    /// Recommends retention or suspension without granting lifecycle authority.
    fn decide(&self, context: &Self::Context) -> ResidencyDecision;
}

/// Default policy that never initiates suspension.
#[derive(Debug, Clone, Copy, Default)]
pub struct KeepResident;

impl ResidencyPolicy for KeepResident {
    type Context = ();

    fn decide(&self, _context: &()) -> ResidencyDecision {
        ResidencyDecision::KeepResident
    }
}

/// Supplies the real lifecycle while the outer owner controls retention.
///
/// Implementations must complete durable handoff before returning a suspension
/// record. Refusal or cancellation must leave borrowed resources usable, or
/// preserve enough adapter-owned progress for an idempotent retry. The owner
/// retains resources across a pending call; it cannot roll back backend effects.
/// Lifecycle admission and authority checks remain the adapter's responsibility.
pub trait ResidencyAdapter {
    /// Store, instance and session resources destroyed after admitted suspension.
    type Live;
    /// Engine and compiled component resources retained during light sleep.
    type CompiledCode;
    /// Durable suspension receipt and information needed to reopen work.
    type Suspended;
    /// An actionable lifecycle or compilation failure.
    type Error;

    /// Requests the actual durable transition while retaining live ownership.
    fn suspend(&mut self, live: &mut Self::Live) -> impl Future<Output = Result<Self::Suspended, Self::Error>>;

    /// Compiles fresh code when waking from deep sleep.
    fn compile(&mut self) -> impl Future<Output = Result<Self::CompiledCode, Self::Error>>;

    /// Reopens retained work using fresh runtime resources and authority.
    ///
    /// Failure or cancellation must preserve the supplied suspension record and
    /// allow an idempotent retry, including any backend effects already applied.
    fn restore(
        &mut self,
        code: &Self::CompiledCode,
        suspended: &Self::Suspended,
    ) -> impl Future<Output = Result<Self::Live, Self::Error>>;
}

/// Owns live, compiled and suspended resources without a background scheduler.
///
/// Policy and adapter calls use their concrete types. This removes compulsory
/// virtual calls and boxing from this seam, not the cost of lifecycle work.
pub struct ResidencyOwner<A: ResidencyAdapter, P = KeepResident> {
    owned: Option<Owned<A>>,
    adapter: A,
    policy: P,
}

enum Owned<A: ResidencyAdapter> {
    Resident {
        live: A::Live,
        code: A::CompiledCode,
    },
    Sleeping {
        suspended: A::Suspended,
        code: Option<A::CompiledCode>,
    },
}

impl<A: ResidencyAdapter> ResidencyOwner<A> {
    /// Takes ownership of an already admitted live runtime and its code.
    pub fn new(adapter: A, code: A::CompiledCode, live: A::Live) -> Self {
        Self {
            owned: Some(Owned::Resident { live, code }),
            adapter,
            policy: KeepResident,
        }
    }
}

impl<A: ResidencyAdapter, P> ResidencyOwner<A, P> {
    /// Replaces policy without performing any lifecycle operation.
    pub fn with_policy<Q>(self, policy: Q) -> ResidencyOwner<A, Q> {
        ResidencyOwner {
            owned: self.owned,
            adapter: self.adapter,
            policy,
        }
    }

    /// Allows runtime tuning without changing the policy's concrete type.
    pub fn policy_mut(&mut self) -> &mut P {
        &mut self.policy
    }

    /// The resources currently retained by this owner.
    #[expect(
        clippy::expect_used,
        reason = "the owned state is only taken inside a method that puts it back before returning"
    )]
    pub fn state(&self) -> ResidencyState {
        match self.owned.as_ref().expect("owned residency state") {
            Owned::Resident { .. } => ResidencyState::Resident,
            Owned::Sleeping { code: Some(_), .. } => ResidencyState::LightSleep,
            Owned::Sleeping { code: None, .. } => ResidencyState::DeepSleep,
        }
    }

    /// Live resources, when the owner is resident.
    #[expect(
        clippy::expect_used,
        reason = "the owned state is only taken inside a method that puts it back before returning"
    )]
    pub fn live(&self) -> Option<&A::Live> {
        match self.owned.as_ref().expect("owned residency state") {
            Owned::Resident { live, .. } => Some(live),
            Owned::Sleeping { .. } => None,
        }
    }

    /// Exclusive access to the current live runtime.
    #[expect(
        clippy::expect_used,
        reason = "the owned state is only taken inside a method that puts it back before returning"
    )]
    pub fn live_mut(&mut self) -> Option<&mut A::Live> {
        match self.owned.as_mut().expect("owned residency state") {
            Owned::Resident { live, .. } => Some(live),
            Owned::Sleeping { .. } => None,
        }
    }

    /// This owner's retained code handles, if any.
    #[expect(
        clippy::expect_used,
        reason = "the owned state is only taken inside a method that puts it back before returning"
    )]
    pub fn compiled_code(&self) -> Option<&A::CompiledCode> {
        match self.owned.as_ref().expect("owned residency state") {
            Owned::Resident { code, .. } => Some(code),
            Owned::Sleeping { code, .. } => code.as_ref(),
        }
    }

    /// The durable receipt retained throughout sleep and failed wake attempts.
    #[expect(
        clippy::expect_used,
        reason = "the owned state is only taken inside a method that puts it back before returning"
    )]
    pub fn suspended(&self) -> Option<&A::Suspended> {
        match self.owned.as_ref().expect("owned residency state") {
            Owned::Resident { .. } => None,
            Owned::Sleeping { suspended, .. } => Some(suspended),
        }
    }

    /// Restores sleeping work; failure retains its durable suspension record.
    ///
    /// Successfully recompiled code is cached even if reopening then fails or
    /// is cancelled. Such an owner remains in light sleep for a later retry.
    #[expect(
        clippy::expect_used,
        reason = "the owned state is only taken inside a method that puts it back before returning"
    )]
    pub async fn wake(&mut self) -> Result<ResidencyState, A::Error> {
        let live = match self.owned.as_mut().expect("owned residency state") {
            Owned::Resident { .. } => return Ok(ResidencyState::Resident),
            Owned::Sleeping { suspended, code } => {
                if code.is_none() {
                    *code = Some(self.adapter.compile().await?);
                }
                self.adapter
                    .restore(code.as_ref().expect("compiled sleeping code"), suspended)
                    .await?
            }
        };
        let Owned::Sleeping { suspended, code } = self.owned.take().expect("owned residency state") else {
            unreachable!("waking a sleeping owner")
        };
        self.owned = Some(Owned::Resident {
            live,
            code: code.expect("restored compiled code"),
        });
        drop(suspended);
        Ok(self.state())
    }
}

impl<A: ResidencyAdapter, P: ResidencyPolicy> ResidencyOwner<A, P> {
    /// Applies a sleep recommendation through the real lifecycle adapter.
    ///
    /// Refusal or dropping a pending transition retains owned resources; the
    /// adapter must also satisfy its cancellation and retry contract. A
    /// sleeping owner may deepen light sleep without suspending again; waking
    /// remains explicit through [`Self::wake`].
    #[expect(
        clippy::expect_used,
        reason = "the owned state is only taken inside a method that puts it back before returning"
    )]
    pub async fn consider_sleep(&mut self, context: &P::Context) -> Result<ResidencyState, A::Error> {
        let ResidencyDecision::Suspend(depth) = self.policy.decide(context) else {
            return Ok(self.state());
        };
        if let Owned::Resident { live, .. } = self.owned.as_mut().expect("owned residency state") {
            let suspended = self.adapter.suspend(live).await?;
            let Owned::Resident { live, code } = self.owned.take().expect("owned residency state") else {
                unreachable!("suspending a resident owner")
            };
            self.owned = Some(Owned::Sleeping {
                suspended,
                code: Some(code),
            });
            drop(live);
        }
        if depth == SleepDepth::Deep
            && let Owned::Sleeping { code, .. } = self.owned.as_mut().expect("owned residency state")
        {
            drop(code.take());
        }
        Ok(self.state())
    }
}
