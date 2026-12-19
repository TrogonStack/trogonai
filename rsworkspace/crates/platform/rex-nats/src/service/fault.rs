use buffa_types::google::protobuf::Any;
use grpc_nats_micro::{ServiceErrorCode, ServiceFault};
use trogonai_proto::google::rpc::{Code, ErrorInfo, Status};

use crate::constants::ERROR_DOMAIN;
use crate::projection::ProjectionError;
use crate::rex_client::RexClientError;

pub(crate) fn fault(
    code: Code,
    reason: &'static str,
    message: &'static str,
    metadata: impl IntoIterator<Item = (&'static str, String)>,
) -> ServiceFault {
    let info = ErrorInfo {
        reason: reason.to_owned(),
        domain: ERROR_DOMAIN.to_owned(),
        metadata: metadata
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    };
    let status = Status {
        code: code as i32,
        message: message.to_owned(),
        details: vec![Any::pack(&info, ErrorInfo::TYPE_URL)],
    };
    let code = ServiceErrorCode::new(code as i32).unwrap_or(ServiceErrorCode::INTERNAL);
    ServiceFault::with_code(code, status)
}

pub(crate) fn request_malformed() -> ServiceFault {
    fault(
        Code::INVALID_ARGUMENT,
        "REQUEST_MALFORMED",
        "The request payload is malformed or its layout is invalid.",
        [],
    )
}

pub(crate) fn target_mismatch() -> ServiceFault {
    fault(
        Code::INVALID_ARGUMENT,
        "TARGET_MISMATCH",
        "The subject target and payload target differ.",
        [],
    )
}

pub(crate) fn permission_denied(method: crate::subjects::AdapterMethod) -> ServiceFault {
    if method.is_input() {
        fault(
            Code::PERMISSION_DENIED,
            "INPUT_NOT_ALLOWED",
            "Input is not authorized for this block.",
            [],
        )
    } else {
        fault(
            Code::PERMISSION_DENIED,
            "METHOD_NOT_ALLOWED",
            "This principal is not authorized for the requested method and target.",
            [],
        )
    }
}

pub(crate) fn projection_fault(error: ProjectionError) -> ServiceFault {
    match error {
        ProjectionError::Unavailable | ProjectionError::NotImplemented(_) => fault(
            Code::UNAVAILABLE,
            "ADAPTER_RESYNCING",
            "The adapter is rebuilding state and cannot serve this request yet.",
            [],
        ),
        ProjectionError::SnapshotExpired => fault(
            Code::FAILED_PRECONDITION,
            "SNAPSHOT_EXPIRED",
            "The pinned snapshot expired; start a new snapshot.",
            [],
        ),
        ProjectionError::StateEpochMismatch => fault(
            Code::FAILED_PRECONDITION,
            "STATE_EPOCH_MISMATCH",
            "The state epoch changed during the operation; restart the snapshot.",
            [],
        ),
        ProjectionError::SessionNotFound(_) => fault(
            Code::NOT_FOUND,
            "SESSION_NOT_FOUND",
            "The session is not present in the adapter state.",
            [],
        ),
        ProjectionError::EmptyStateEpoch | ProjectionError::EmptySnapshotId | ProjectionError::InvalidPart { .. } => {
            request_malformed()
        }
    }
}

pub(crate) fn rex_fault(error: RexClientError) -> ServiceFault {
    rex_fault_with(error, Vec::new())
}

fn rex_fault_with(error: RexClientError, mut metadata: Vec<(&'static str, String)>) -> ServiceFault {
    match error {
        RexClientError::NotImplemented(_) => fault(
            Code::UNIMPLEMENTED,
            "REX_METHOD_UNSUPPORTED",
            "The connected Rex build does not support this method.",
            metadata,
        ),
        RexClientError::Connect(_)
        | RexClientError::NotConnected
        | RexClientError::EventStreamEnded
        | RexClientError::EventSequence { .. } => rex_unavailable(metadata),
        RexClientError::Timeout => fault(
            Code::DEADLINE_EXCEEDED,
            "REX_TIMEOUT",
            "Rex did not answer in time; the effect is unknown.",
            metadata,
        ),
        RexClientError::MessageTooLarge { .. } => fault(
            Code::RESOURCE_EXHAUSTED,
            "REX_LIMIT_REACHED",
            "The request exceeds the Rex message size limit.",
            metadata,
        ),
        RexClientError::KeyLowering(_) => request_malformed(),
        RexClientError::KeyDelivery { index, source } => {
            metadata.push(("key_index", index.to_string()));
            rex_fault_with(*source, metadata)
        }
        RexClientError::Endpoint(_) | RexClientError::Protocol(_) => host_internal(metadata),
        RexClientError::Rex { code, .. } => rex_code_fault(&code, metadata),
        RexClientError::Call(message) => rex_code_fault(&message, metadata),
    }
}

fn rex_code_fault(message: &str, mut metadata: Vec<(&'static str, String)>) -> ServiceFault {
    let message = message.to_ascii_lowercase();
    let codes = [
        ("method_not_found", Code::UNIMPLEMENTED, "REX_METHOD_UNSUPPORTED"),
        ("session_not_found", Code::NOT_FOUND, "REX_NOT_FOUND"),
        ("not_found", Code::NOT_FOUND, "REX_NOT_FOUND"),
        ("bad_request", Code::INVALID_ARGUMENT, "REX_BAD_REQUEST"),
        ("conflict", Code::ABORTED, "REX_CONFLICT"),
        ("not_supported", Code::UNIMPLEMENTED, "REX_METHOD_UNSUPPORTED"),
        ("too_large", Code::RESOURCE_EXHAUSTED, "REX_LIMIT_REACHED"),
        ("timeout", Code::DEADLINE_EXCEEDED, "REX_TIMEOUT"),
        ("client_unavailable", Code::UNAVAILABLE, "REX_CLIENT_UNAVAILABLE"),
        ("refused", Code::PERMISSION_DENIED, "REX_REFUSED"),
        ("unavailable", Code::UNAVAILABLE, "REX_UNAVAILABLE"),
    ];
    let matched = codes
        .into_iter()
        .find(|(needle, _, _)| message == *needle)
        .or_else(|| codes.into_iter().find(|(needle, _, _)| message.contains(needle)));

    match matched {
        Some((rex_code, code, reason)) => {
            metadata.push(("rex_code", rex_code.to_owned()));
            fault(code, reason, "Rex could not complete the request.", metadata)
        }
        None => host_internal(metadata),
    }
}

pub(crate) fn host_internal(metadata: Vec<(&'static str, String)>) -> ServiceFault {
    fault(
        Code::INTERNAL,
        "HOST_INTERNAL",
        "The adapter could not complete the Rex call.",
        metadata,
    )
}

fn rex_unavailable(metadata: Vec<(&'static str, String)>) -> ServiceFault {
    fault(
        Code::UNAVAILABLE,
        "REX_UNAVAILABLE",
        "Rex is temporarily unavailable.",
        metadata,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round2_specific_rex_error_codes_precede_generic_matches() {
        for (name, code, reason) in [
            ("method_not_found", Code::UNIMPLEMENTED, "REX_METHOD_UNSUPPORTED"),
            ("session_not_found", Code::NOT_FOUND, "REX_NOT_FOUND"),
        ] {
            let fault = rex_fault(RexClientError::Rex {
                code: name.to_owned(),
                status: 404,
            });
            assert_eq!(fault.code().code(), code);
            let info = fault.status().details[0]
                .unpack_if::<ErrorInfo>(ErrorInfo::TYPE_URL)
                .expect("decode")
                .expect("ErrorInfo");
            assert_eq!(info.reason, reason);
            assert_eq!(info.metadata["rex_code"], name);
        }
    }
}
