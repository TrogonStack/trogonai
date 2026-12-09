//! Conversions between principals and their stored protobuf form.

use trogonai_proto::board::v1 as board_v1;
use trogonai_proto::board::v1::__buffa::oneof::principal::Kind as PrincipalKind;

use crate::board::{Principal, PrincipalId};

pub(crate) fn principal_to_proto(value: &Principal) -> board_v1::Principal {
    let id = |id: &PrincipalId| {
        Box::new(board_v1::PrincipalId {
            value: id.as_str().to_owned(),
        })
    };
    let kind = match value {
        Principal::Person(value) => PrincipalKind::Person(id(value)),
        Principal::Workload(value) => PrincipalKind::Workload(id(value)),
    };
    board_v1::Principal { kind: Some(kind) }
}

/// The principal a stored record names, or `None` when the record is malformed.
pub(crate) fn principal_from_proto(value: &board_v1::Principal) -> Option<Principal> {
    let id = |id: &board_v1::PrincipalId| PrincipalId::try_from(id.value.clone()).ok();
    match value.kind.as_ref()? {
        PrincipalKind::Person(value) => id(value).map(Principal::Person),
        PrincipalKind::Workload(value) => id(value).map(Principal::Workload),
    }
}
