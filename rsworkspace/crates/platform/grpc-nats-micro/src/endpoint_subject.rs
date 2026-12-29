//! One concrete publishable RPC address (ADR 0016 §2).

use std::sync::Arc;

use trogon_nats::subject_conformance::{SubjectViolationError, validate_published_subject};

use crate::method_name::MethodName;
use crate::protobuf_package::ProtobufPackage;
use crate::service_name::ServiceName;
use crate::subject_prefix::SubjectPrefix;

/// The validated prefix used to derive a prefix-service-method subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointPrefix {
    Configured(SubjectPrefix),
    Package(ProtobufPackage),
}

impl EndpointPrefix {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Configured(prefix) => prefix.as_str(),
            Self::Package(package) => package.as_str(),
        }
    }
}

impl std::fmt::Display for EndpointPrefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why the subject derived from otherwise valid components is not a subject
/// this binding may publish to.
///
/// The components are kept as they were validated, so a caller can act on the
/// one that pushed the derivation over budget instead of re-parsing a rendered
/// subject.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("derived endpoint subject {subject_prefix}.{service_name}.{method_name} is not a conformant published subject")]
pub struct EndpointSubjectError {
    pub subject_prefix: EndpointPrefix,
    pub service_name: ServiceName,
    pub method_name: MethodName,
    #[source]
    pub source: SubjectViolationError,
}

/// A validated literal or layout-derived subject.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EndpointSubject(Arc<str>);

impl EndpointSubject {
    pub fn new(
        subject_prefix: &SubjectPrefix,
        service_name: &ServiceName,
        method_name: &MethodName,
    ) -> Result<Self, EndpointSubjectError> {
        Self::prefix_service_method(
            EndpointPrefix::Configured(subject_prefix.clone()),
            service_name,
            method_name,
        )
    }

    pub(crate) fn prefix_service_method(
        subject_prefix: EndpointPrefix,
        service_name: &ServiceName,
        method_name: &MethodName,
    ) -> Result<Self, EndpointSubjectError> {
        Self::literal(format!("{subject_prefix}.{service_name}.{method_name}")).map_err(|source| EndpointSubjectError {
            subject_prefix,
            service_name: service_name.clone(),
            method_name: method_name.clone(),
            source,
        })
    }

    pub(crate) fn literal(subject: String) -> Result<Self, SubjectViolationError> {
        validate_published_subject(&subject)?;
        Ok(Self(subject.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for EndpointSubject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests;
