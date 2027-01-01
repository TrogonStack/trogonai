use crate::telemetry::FaultOrigin;
use buffa::Enumeration as _;
use grpc_nats_micro::{ServiceErrorCode, ServiceFault};
use trogon_decider_runtime::{AdmissionError, CommandError, DecisionError, ReplayError, StoreError};
use trogon_peer_service::{EnrollServiceError, ExecutionError, HistoryError, PeerApplicationError, PeerPortError};
use trogonai_base_proto::google::rpc::{Code, Status};

fn fault(code: Code, message: &'static str) -> ServiceFault {
    ServiceFault::with_code(
        ServiceErrorCode::new(code.to_i32()).unwrap_or(ServiceErrorCode::INTERNAL),
        Status {
            message: message.into(),
            ..Default::default()
        },
    )
}
fn observed_fault(origin: FaultOrigin, code: Code, message: &'static str) -> ServiceFault {
    crate::telemetry::record_fault(origin, code);
    fault(code, message)
}
fn history<R>(error: HistoryError<R>) -> ServiceFault {
    match error {
        HistoryError::Read(_) => {
            observed_fault(FaultOrigin::HistoryRead, Code::UNAVAILABLE, "peer storage unavailable")
        }
        HistoryError::Limit => fault(Code::RESOURCE_EXHAUSTED, "peer history limit reached"),
        HistoryError::Decode(_) | HistoryError::UnknownEvent | HistoryError::Evolve(_) | HistoryError::Incomplete => {
            observed_fault(FaultOrigin::HistoryIntegrity, Code::INTERNAL, "peer history invalid")
        }
    }
}
fn execution<D, R, A>(error: ExecutionError<D, R, A>) -> ServiceFault {
    match error {
        CommandError::Admission(AdmissionError::Unauthorized(_)) => {
            fault(Code::PERMISSION_DENIED, "peer operation denied")
        }
        CommandError::Decision(DecisionError::Rejected(_)) => {
            fault(Code::FAILED_PRECONDITION, "peer precondition failed")
        }
        CommandError::Store(StoreError::ReadStream(_)) => observed_fault(
            FaultOrigin::ExecutionReadStream,
            Code::UNAVAILABLE,
            "peer storage unavailable",
        ),
        CommandError::Store(StoreError::ReadSnapshot(never))
        | CommandError::Replay(ReplayError::InvalidSnapshot(never))
        | CommandError::Decision(DecisionError::Terminal { outcome: never, .. }) => match never {},
        CommandError::Store(StoreError::Append(_)) => observed_fault(
            FaultOrigin::ExecutionAppend,
            Code::UNAVAILABLE,
            "peer storage unavailable",
        ),
        CommandError::Admission(AdmissionError::Overloaded(_))
        | CommandError::Replay(ReplayError::LimitExceeded(_)) => {
            fault(Code::RESOURCE_EXHAUSTED, "peer capacity exhausted")
        }
        CommandError::Admission(AdmissionError::PreconditionConflict(_)) => {
            fault(Code::ABORTED, "peer revision conflict")
        }
        CommandError::Decision(DecisionError::Evolve(_))
        | CommandError::Encode(_)
        | CommandError::Replay(
            ReplayError::Evolve(_)
            | ReplayError::Decode(_)
            | ReplayError::SnapshotAheadOfStream(_)
            | ReplayError::ReadAfterOverflow(_),
        ) => observed_fault(FaultOrigin::ExecutionIntegrity, Code::INTERNAL, "peer execution failed"),
    }
}
pub(crate) fn application<R, A>(error: PeerApplicationError<R, A>) -> ServiceFault {
    match error {
        PeerApplicationError::Input | PeerApplicationError::Value(_) | PeerApplicationError::Observation(_) => {
            fault(Code::INVALID_ARGUMENT, "invalid peer request")
        }
        PeerApplicationError::Scope | PeerApplicationError::Denied(_) => {
            fault(Code::PERMISSION_DENIED, "peer operation denied")
        }
        PeerApplicationError::History(error) => history(error),
        PeerApplicationError::LifetimeHistory(error) => match error {
            HistoryError::Read(_) => {
                observed_fault(FaultOrigin::HistoryRead, Code::UNAVAILABLE, "peer storage unavailable")
            }
            HistoryError::Limit => fault(Code::RESOURCE_EXHAUSTED, "peer capacity exhausted"),
            HistoryError::Decode(_)
            | HistoryError::UnknownEvent
            | HistoryError::Evolve(_)
            | HistoryError::Incomplete => {
                observed_fault(FaultOrigin::HistoryIntegrity, Code::INTERNAL, "peer execution failed")
            }
        },
        PeerApplicationError::Heartbeat(error) => execution(error),
        PeerApplicationError::Detach(error) => execution(error),
        PeerApplicationError::Message(error) => execution(error),
        PeerApplicationError::Port(error) => match error {
            PeerPortError::Denied => fault(Code::PERMISSION_DENIED, "peer operation denied"),
            PeerPortError::Conflict => fault(Code::ABORTED, "peer record conflict"),
            PeerPortError::Unavailable => fault(Code::UNAVAILABLE, "peer port unavailable"),
            PeerPortError::Backend(_) => {
                observed_fault(FaultOrigin::PortBackend, Code::UNAVAILABLE, "peer port unavailable")
            }
            PeerPortError::Integrity => fault(Code::INTERNAL, "peer integrity check failed"),
        },
        PeerApplicationError::Time(_) | PeerApplicationError::Evidence(_) => {
            fault(Code::FAILED_PRECONDITION, "peer precondition failed")
        }
        PeerApplicationError::Context(_) => {
            observed_fault(FaultOrigin::Context, Code::INTERNAL, "peer execution failed")
        }
        PeerApplicationError::Principal(_) => fault(Code::INTERNAL, "peer execution failed"),
    }
}
pub(crate) fn enrollment<R, A>(error: EnrollServiceError<R, A>) -> ServiceFault {
    match error {
        EnrollServiceError::Time(_) => fault(Code::FAILED_PRECONDITION, "peer precondition failed"),
        EnrollServiceError::Scope => fault(Code::PERMISSION_DENIED, "peer operation denied"),
        EnrollServiceError::MissingInput { .. } | EnrollServiceError::InvalidInput { .. } => {
            fault(Code::INVALID_ARGUMENT, "invalid peer request")
        }
        EnrollServiceError::Execution(error) => execution(error),
        EnrollServiceError::Attach(CommandError::Store(StoreError::ReadStream(error))) => history(error),
        EnrollServiceError::Attach(error) => execution(error),
        EnrollServiceError::History(error) => history(error),
        EnrollServiceError::ResumeGuard(_) => fault(Code::FAILED_PRECONDITION, "peer attachment changed"),
        EnrollServiceError::Principal(_) | EnrollServiceError::ResumeReference(_) => {
            fault(Code::INTERNAL, "peer execution failed")
        }
    }
}

#[cfg(test)]
mod tests;
