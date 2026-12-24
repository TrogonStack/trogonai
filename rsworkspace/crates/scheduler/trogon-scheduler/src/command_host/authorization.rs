use trogon_decider_runtime::{AuthorizationDeniedError, CommandAuthorizer, CommandPrincipal, Decider};

use crate::commands::domain::{Delivery, DeliveryRoute, SamplingSubject, ScheduleId};
use crate::processor::execution::reconciliation::ScheduleSubject;
use crate::{CreateSchedule, PauseSchedule, RemoveSchedule, ResumeSchedule, ScheduleOwner};

/// A host must explicitly admit both publishing and sampling on each subject.
pub enum SubjectAccess<'a> {
    Deliver(&'a DeliveryRoute),
    Sample(&'a SamplingSubject),
}

pub(super) struct OwnerPolicy<A>(pub(super) A);

pub(super) trait ScheduleCommand: Decider<StreamId = ScheduleId> {
    fn delivery(&self) -> Option<&Delivery> {
        None
    }
}

impl ScheduleCommand for CreateSchedule {
    fn delivery(&self) -> Option<&Delivery> {
        Some(&self.delivery)
    }
}
impl ScheduleCommand for PauseSchedule {}
impl ScheduleCommand for ResumeSchedule {}
impl ScheduleCommand for RemoveSchedule {}

impl<A, C: ScheduleCommand> CommandAuthorizer<C> for OwnerPolicy<A>
where
    A: Fn(&CommandPrincipal, SubjectAccess<'_>) -> bool,
{
    fn authorize(&self, principal: &CommandPrincipal, command: &C) -> Result<(), AuthorizationDeniedError> {
        let denied = || AuthorizationDeniedError::new("schedule access denied");
        if !ScheduleOwner::from_principal(principal).owns(command.stream_id()) {
            return Err(denied());
        }
        if let Some(Delivery::NatsEvent { route, source, .. }) = command.delivery() {
            if ScheduleSubject::is_scheduler_internal(route.as_str())
                || !(self.0)(principal, SubjectAccess::Deliver(route))
            {
                return Err(denied());
            }
            if let Some(source) = source
                && (ScheduleSubject::is_scheduler_internal(source.subject().as_str())
                    || !(self.0)(principal, SubjectAccess::Sample(source.subject())))
            {
                return Err(denied());
            }
        }
        Ok(())
    }
}
