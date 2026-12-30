use super::{Act, ActBuilder, Active, Decider, Events, Evolve, EvolveError, TerminalOutcome};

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

/// Failure to admit a command, decide it, or apply its events.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecisionError<DecideError, EvolveError, Outcome = std::convert::Infallible> {
    /// The stream had already ended before this command.
    #[error("stream already terminal")]
    Terminal(Outcome),
    /// The domain rejected the admitted command.
    #[error("decide failed: {0}")]
    Decide(#[source] DecideError),
    /// An event could not be applied to the provisional state.
    #[error("evolve failed: {0}")]
    Evolve(#[source] EvolveError),
}

/// A successful decision returns the complete batch and its resulting state.
pub type DecisionResult<C> = Result<
    (<C as Decider>::State, Events<<C as Decider>::Event>),
    DecisionError<<C as Decider>::DecideError, EvolveError<C>, TerminalOutcome<C>>,
>;

/// Checks admission once, then applies the whole decision atomically in memory.
///
/// Reaching a terminal outcome during this decision is a success. The next
/// command sees [`DecisionError::Terminal`] before its domain logic runs.
#[allow(
    clippy::disallowed_methods,
    reason = "decider runtime entry point; the disallowed_methods rule targets test code calling decide/evolve directly"
)]
pub fn evaluate_decision<C>(state: C::State, command: &C) -> DecisionResult<C>
where
    C: Decider,
{
    let active = Active::try_new(&state).map_err(|error| DecisionError::Terminal(error.outcome))?;
    C::decide(active, command)
        .map_err(DecisionError::Decide)?
        .handle(state, command)
}

impl<S> Active<'_, S> {
    /// Delegates an admitted decision to a command on the same state.
    ///
    /// Resolves any `Act` against a copy of the checked state. A wrapper can
    /// reuse the resulting events without checking admission a second time.
    #[allow(clippy::disallowed_methods, reason = "delegation uses the same checked state")]
    pub fn evaluate<C>(self, command: &C) -> DecisionResult<C>
    where
        C: Decider<State = S>,
        S: Clone + crate::DeciderState<C::Event>,
    {
        let state = (*self).clone();
        C::decide(self, command)
            .map_err(DecisionError::Decide)?
            .handle(state, command)
    }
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
    /// # use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, WritePrecondition};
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
    /// #     fn terminal_outcome(&self) -> Option<&Self::Outcome> { None }
    /// # }
    /// # impl Decider for PlaceAndDiscount {
    /// #     type StreamId = str;
    /// #     type State = OrderState;
    /// #     type Event = OrderEvent;
    /// #     type DecideError = PlaceAndDiscountError;
    /// #     const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    /// #     fn stream_id(&self) -> &str { &self.order_id }
    /// #     fn decide(_: Active<'_, OrderState>, cmd: &Self) -> Result<Decision<Self>, PlaceAndDiscountError> {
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

    #[allow(
        clippy::disallowed_methods,
        reason = "decider runtime entry point; the disallowed_methods rule targets test code calling decide/evolve directly"
    )]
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
