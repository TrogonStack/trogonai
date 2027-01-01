use super::{Act, ActBuilder, Active, Decider, Events, Evolve, EvolveError, Terminal};
use std::convert::Infallible;

/// Outcome of [`Decider::decide`].
///
/// A decision either carries a concrete batch of [`Events`] or a deferred plan
/// ([`Act`]) whose steps run lazily so each step observes the state produced by the
/// previous step's events.
#[derive(Debug)]
#[non_exhaustive]
pub enum Decision<C>
where
    C: Decider,
{
    /// One or more events to be applied in order.
    Events(Events<C::Event>),
    /// A multi-step plan, evaluated against the evolving state.
    Act(Act<C>),
}

// An open-ended stream can never supply a terminal state in an error.
impl Terminal for Infallible {
    type Outcome = Infallible;

    fn terminal_outcome(state: crate::TerminalCheck<Self>) -> Option<Self::Outcome> {
        match *state {}
    }
}

/// Failure to admit a command, decide it, or apply its events.
#[derive(Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecisionError<Rejection, EvolveError, State: Terminal> {
    /// The stream had already ended before this command.
    #[error("stream already terminal")]
    Terminal {
        /// The state that refused admission, moved from the replay.
        state: State,
        /// The domain reason this stream ended.
        outcome: State::Outcome,
    },
    /// The domain rejected the admitted command.
    #[error("command rejected: {0}")]
    Rejected(#[source] Rejection),
    /// An event could not be applied to the provisional state.
    #[error("evolve failed: {0}")]
    Evolve(#[source] EvolveError),
}

// Terminal state may contain private domain data. Keep it out of error diagnostics.
impl<R: std::fmt::Debug, E: std::fmt::Debug, S: Terminal> std::fmt::Debug for DecisionError<R, E, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Terminal { outcome, .. } => f
                .debug_struct("Terminal")
                .field("outcome", outcome)
                .finish_non_exhaustive(),
            Self::Rejected(error) => f.debug_tuple("Rejected").field(error).finish(),
            Self::Evolve(error) => f.debug_tuple("Evolve").field(error).finish(),
        }
    }
}

/// A successful decision returns the complete batch and its resulting state.
pub type DecisionResult<C> = Result<
    (<C as Decider>::State, Events<<C as Decider>::Event>),
    DecisionError<<C as Decider>::DecideError, EvolveError<C>, <C as Decider>::State>,
>;

/// Checks admission once, then applies the whole decision atomically in memory.
///
/// Reaching a terminal outcome during this decision is a success. The next
/// command sees [`DecisionError::Terminal`] before its domain logic runs.
#[allow(
    clippy::disallowed_methods,
    reason = "this entry point checks admission before calling decide"
)]
pub fn evaluate_decision<C>(state: C::State, command: &C) -> DecisionResult<C>
where
    C: Decider,
{
    let active = match Active::try_new(&state) {
        Ok(active) => active,
        Err(outcome) => return Err(DecisionError::Terminal { state, outcome }),
    };
    C::decide(active, command)
        .map_err(DecisionError::Rejected)?
        .handle(state, command)
}

impl<C> Decision<C>
where
    C: Decider,
{
    /// Wraps a single event as a decision.
    pub fn event(event: impl Into<C::Event>) -> Self {
        Self::Events(Events::one(event.into()))
    }

    /// Wraps a non-empty batch of events as a decision.
    pub fn events(events: Events<C::Event>) -> Self {
        Self::Events(events)
    }

    /// Starts a multi-step decision builder.
    ///
    /// Add steps with [`ActBuilder::execute`], then terminate the chain by converting
    /// it into a `Result<Decision<C>, C::DecideError>` with `.into()`. Each step
    /// observes the state that would result from applying every previous step's events.
    ///
    /// # Example
    ///
    /// ```
    /// # use trogon_decider_engine::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
    /// # struct PlaceAndDiscount { order_id: String }
    /// # #[derive(Debug, PartialEq, Eq)]
    /// # enum OrderEvent {
    /// #     Placed { order_id: String },
    /// #     Discounted { order_id: String },
    /// # }
    /// # #[derive(Debug, PartialEq, Eq)]
    /// # enum OrderState { New, Placed }
    /// # #[derive(thiserror::Error, Debug, PartialEq, Eq)]
    /// # enum PlaceAndDiscountError {
    /// #     #[error("order is not placed")]
    /// #     NotPlaced,
    /// # }
    /// # #[derive(thiserror::Error, Debug, PartialEq, Eq)]
    /// # #[error("invalid order event")]
    /// # struct PlaceAndDiscountEvolveError;
    /// # impl Default for OrderState { fn default() -> Self { Self::New } }
    /// # impl Evolve<OrderEvent> for OrderState {
    /// #     type Error = PlaceAndDiscountEvolveError;
    /// #     fn evolve(self, event: &OrderEvent) -> Result<Self, Self::Error> {
    /// #         match event { OrderEvent::Placed { .. } | OrderEvent::Discounted { .. } => Ok(Self::Placed) }
    /// #     }
    /// # }
    /// # impl Terminal for OrderState {
    /// #     type Outcome = std::convert::Infallible;
    /// #     fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> { None }
    /// # }
    /// # impl Decider for PlaceAndDiscount {
    /// #     type StreamId = str;
    /// #     type State = OrderState;
    /// #     type Event = OrderEvent;
    /// #     type DecideError = PlaceAndDiscountError;
    /// #     const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    /// #     fn stream_id(&self) -> &str { &self.order_id }
    /// #     fn decide(_: Active<OrderState>, cmd: &Self) -> Result<Decision<Self>, PlaceAndDiscountError> {
    /// #         Ok(Decision::event(OrderEvent::Placed { order_id: cmd.order_id.clone() }))
    /// #     }
    /// # }
    /// let decision: Result<Decision<PlaceAndDiscount>, _> =
    ///     Decision::<PlaceAndDiscount>::act()
    ///         .execute(|_state, cmd| Decision::event(OrderEvent::Placed {
    ///             order_id: cmd.order_id.clone(),
    ///         }))
    ///         .execute(|state, cmd| match state {
    ///             OrderState::Placed => Ok(Decision::event(OrderEvent::Discounted {
    ///                 order_id: cmd.order_id.clone(),
    ///             })),
    ///             OrderState::New => Err(PlaceAndDiscountError::NotPlaced),
    ///         })
    ///         .into();
    /// assert!(decision.is_ok());
    /// ```
    pub const fn act() -> ActBuilder<C> {
        ActBuilder::new()
    }

    pub(crate) fn handle(self, mut state: C::State, command: &C) -> DecisionResult<C> {
        match self {
            Self::Events(events) => {
                for event in events.iter() {
                    state = state.evolve(event).map_err(DecisionError::Evolve)?;
                }

                Ok((state, events))
            }
            Self::Act(act) => act.run(state, command),
        }
    }
}

impl<C> From<Decision<C>> for Result<Decision<C>, C::DecideError>
where
    C: Decider,
{
    fn from(decision: Decision<C>) -> Self {
        Ok(decision)
    }
}
