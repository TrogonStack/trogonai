use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole as ProtoWorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1 as proto;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::__buffa::oneof::policy_subject::Subject as Arm;

use super::ProtoConversionError;
use crate::agent_id::AgentId;
use crate::node_id::NodeId;
use crate::subject::Subject;
use crate::workload_role::WorkloadRole;

impl TryFrom<&proto::PolicySubject> for Subject {
    type Error = ProtoConversionError;

    fn try_from(value: &proto::PolicySubject) -> Result<Self, Self::Error> {
        match value.subject.as_ref() {
            Some(Arm::AgentId(id)) => Ok(Self::Agent(AgentId::try_from(id.as_ref())?)),
            Some(Arm::Node(id)) => Ok(Self::Node(NodeId::try_from(id.as_ref())?)),
            Some(Arm::Workload(role)) => {
                let role = role.as_known().ok_or(ProtoConversionError::UnknownEnumValue {
                    enumeration: "WorkloadRole",
                    value: role.to_i32(),
                })?;
                let role = match role {
                    ProtoWorkloadRole::WORKLOAD_ROLE_UNSPECIFIED => {
                        return Err(ProtoConversionError::UnknownEnumValue {
                            enumeration: "WorkloadRole",
                            value: 0,
                        });
                    }
                    ProtoWorkloadRole::WORKLOAD_ROLE_EGRESS_PROXY => WorkloadRole::EgressProxy,
                    ProtoWorkloadRole::WORKLOAD_ROLE_AGENT => WorkloadRole::Agent,
                    ProtoWorkloadRole::WORKLOAD_ROLE_SUPERVISOR => WorkloadRole::Supervisor,
                    ProtoWorkloadRole::WORKLOAD_ROLE_FILES => WorkloadRole::Files,
                    ProtoWorkloadRole::WORKLOAD_ROLE_LLM_GATEWAY => WorkloadRole::LlmGateway,
                };
                Ok(Self::Workload(role))
            }
            None => Err(ProtoConversionError::MissingField {
                message: "PolicySubject",
                field: "subject",
            }),
        }
    }
}
