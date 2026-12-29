//! One concrete publishable RPC address (ADR 0016 §2).

use std::sync::Arc;

use trogon_nats::subject_conformance::{SubjectViolationError, validate_published_subject};

use crate::method_name::MethodName;
use crate::service_name::ServiceName;
use crate::subject_prefix::SubjectPrefix;

/// Why the subject derived from otherwise valid components is not a subject
/// this binding may publish to.
///
/// The components are kept as they were validated, so a caller can act on the
/// one that pushed the derivation over budget instead of re-parsing a rendered
/// subject.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("derived endpoint subject {subject_prefix}.{service_name}.{method_name} is not a conformant published subject")]
pub struct EndpointSubjectError {
    pub subject_prefix: SubjectPrefix,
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
        let subject = format!("{subject_prefix}.{service_name}.{method_name}");
        validate_published_subject(&subject).map_err(|source| EndpointSubjectError {
            subject_prefix: subject_prefix.clone(),
            service_name: service_name.clone(),
            method_name: method_name.clone(),
            source,
        })?;
        Ok(Self(subject.into()))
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
