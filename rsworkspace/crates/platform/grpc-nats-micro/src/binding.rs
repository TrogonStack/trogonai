//! Binding descriptors: the annotated protobuf service and its `rpc` methods,
//! bound to NATS micro per ADR 0016 §1 and §2.

use std::collections::HashSet;

use trogonai_base_proto::trogon::nats::micro::v1alpha1::{MethodOptions, ServiceOptions, SubjectLayout};

use crate::discovery_metadata::DiscoveryMetadata;
use crate::discovery_metadata_input::DiscoveryMetadataInput;
use crate::endpoint_subject::{EndpointPrefix, EndpointSubject, EndpointSubjectError};
use crate::method_name::MethodName;
use crate::protobuf_package::ProtobufPackage;
use crate::service_name::ServiceName;
use crate::service_version::ServiceVersion;
use crate::service_version_input::ServiceVersionInput;
use crate::subject_prefix::SubjectPrefix;

/// One concrete destination that a client can publish to.
#[derive(Debug, Clone)]
pub struct EndpointBinding {
    method_name: MethodName,
    subject: EndpointSubject,
    metadata: DiscoveryMetadata,
}

impl EndpointBinding {
    pub fn new(
        subject_prefix: &SubjectPrefix,
        service_name: &ServiceName,
        method_name: MethodName,
        metadata: DiscoveryMetadata,
    ) -> Result<Self, EndpointSubjectError> {
        let subject = EndpointSubject::new(subject_prefix, service_name, &method_name)?;
        Ok(Self {
            method_name,
            subject,
            metadata,
        })
    }

    pub fn method_name(&self) -> &MethodName {
        &self.method_name
    }

    pub fn subject(&self) -> &EndpointSubject {
        &self.subject
    }

    /// `MethodOptions.metadata`, which populates this endpoint's discovery
    /// record (ADR 0016 §1).
    pub const fn metadata(&self) -> &DiscoveryMetadata {
        &self.metadata
    }
}

/// Service discovery identity is independent of the concrete or admitted endpoint addresses.
#[derive(Debug, Clone)]
pub struct ServiceDescriptor {
    name: ServiceName,
    version: ServiceVersion,
    description: Option<String>,
    metadata: DiscoveryMetadata,
}

impl ServiceDescriptor {
    pub fn new(name: ServiceName, version: ServiceVersion) -> Self {
        Self {
            name,
            version,
            description: None,
            metadata: DiscoveryMetadata::default(),
        }
    }

    #[must_use = "with_* setters return `self` by value; assign or chain the result"]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    #[must_use = "with_* setters return `self` by value; assign or chain the result"]
    pub fn with_metadata(mut self, metadata: DiscoveryMetadata) -> Self {
        self.metadata = metadata;
        self
    }

    pub fn name(&self) -> &ServiceName {
        &self.name
    }

    pub const fn version(&self) -> &ServiceVersion {
        &self.version
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub const fn metadata(&self) -> &DiscoveryMetadata {
        &self.metadata
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BindingError {
    #[error(transparent)]
    Version(#[from] crate::ServiceVersionError),
    #[error(transparent)]
    Metadata(#[from] crate::DiscoveryMetadataError),
    #[error("unknown NATS subject layout {0}")]
    UnknownLayout(i32),
    #[error("the package-method layout requires a protobuf package")]
    MissingPackage,
    #[error("the prefix-service-method layout requires a prefix or protobuf package")]
    MissingPrefix,
    #[error(transparent)]
    Derivation(#[from] EndpointSubjectError),
    #[error("invalid endpoint subject: {0}")]
    InvalidSubject(#[from] trogon_nats::subject_conformance::SubjectViolationError),
    #[error("RPC method {0} was already registered")]
    DuplicateMethod(MethodName),
    #[error("multiple RPC methods claim subject {0}")]
    Collision(EndpointSubject),
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SelectionError {
    #[error("no such RPC method: {0}")]
    UnknownMethod(String),
    #[error("RPC method {0} requires an explicit choice of subject")]
    Ambiguous(MethodName),
    #[error("RPC method {0} does not allow the selected subject")]
    NotAllowed(MethodName),
}

/// All concrete subjects served by a single RPC handler.
#[derive(Debug, Clone)]
pub struct MethodBinding {
    name: MethodName,
    subjects: Vec<EndpointSubject>,
    metadata: DiscoveryMetadata,
}

impl MethodBinding {
    pub fn method_name(&self) -> &MethodName {
        &self.name
    }

    pub fn subjects(&self) -> &[EndpointSubject] {
        &self.subjects
    }

    pub fn metadata(&self) -> &DiscoveryMetadata {
        &self.metadata
    }

    /// Resolve once when constructing a client. Subject order never implies a preference.
    pub fn select(&self, selected: Option<&str>) -> Result<EndpointBinding, SelectionError> {
        let subject = match (selected, self.subjects.as_slice()) {
            (None, [only]) => only,
            (None, _) => return Err(SelectionError::Ambiguous(self.name.clone())),
            (Some(choice), subjects) => subjects
                .iter()
                .find(|candidate| candidate.as_str() == choice)
                .ok_or_else(|| SelectionError::NotAllowed(self.name.clone()))?,
        };
        Ok(EndpointBinding {
            method_name: self.name.clone(),
            subject: subject.clone(),
            metadata: self.metadata.clone(),
        })
    }
}

/// One micro service. Each method has one handler, irrespective of its route count.
#[derive(Clone)]
pub struct ServiceBinding {
    descriptor: ServiceDescriptor,
    package: Option<ProtobufPackage>,
    subject_prefix: Option<SubjectPrefix>,
    policy: ServiceOptions,
    methods: Vec<MethodBinding>,
    claimed: HashSet<EndpointSubject>,
}

impl std::fmt::Debug for ServiceBinding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("ServiceBinding");
        debug
            .field("name", self.name())
            .field("version", self.version())
            .field("description", &self.description())
            .field("metadata", self.metadata());
        if let Some(package) = &self.package {
            debug.field("package", package);
        }
        if let Some(prefix) = self.subject_prefix() {
            debug.field("subject_prefix", prefix);
        }
        debug.field("endpoints", &self.methods).finish()
    }
}

impl ServiceBinding {
    pub fn new(name: ServiceName, version: ServiceVersion, subject_prefix: SubjectPrefix) -> Self {
        Self {
            descriptor: ServiceDescriptor::new(name, version),
            package: None,
            subject_prefix: Some(subject_prefix),
            policy: ServiceOptions::default(),
            methods: Vec::new(),
            claimed: HashSet::new(),
        }
    }

    /// Bind the generated annotation once. The deployment prefix overrides the
    /// package only for the prefix-service-method layout.
    pub fn from_options(
        name: ServiceName,
        default_version: ServiceVersion,
        package: Option<ProtobufPackage>,
        subject_prefix: Option<SubjectPrefix>,
        options: ServiceOptions,
    ) -> Result<Self, BindingError> {
        for layout in &options.subject_layouts {
            if layout.as_known().is_none() {
                return Err(BindingError::UnknownLayout(layout.to_i32()));
            }
        }
        let version = match options.version.as_deref() {
            Some(value) => ServiceVersion::from_input(&ServiceVersionInput::new(value))?,
            None => default_version,
        };
        let descriptor = ServiceDescriptor {
            name,
            version,
            description: options.description.clone(),
            metadata: DiscoveryMetadata::from_input(&DiscoveryMetadataInput::new(&options.metadata))?,
        };
        Ok(Self {
            descriptor,
            package,
            subject_prefix,
            policy: options,
            methods: Vec::new(),
            claimed: HashSet::new(),
        })
    }

    /// Content negotiation policy for dispatchers using [`crate::answer`].
    pub fn policy(&self) -> &ServiceOptions {
        &self.policy
    }

    #[must_use = "with_* setters return `self` by value; assign or chain the result"]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.descriptor = self.descriptor.with_description(description);
        self
    }

    #[must_use = "with_* setters return `self` by value; assign or chain the result"]
    pub fn with_metadata(mut self, metadata: DiscoveryMetadata) -> Self {
        self.descriptor = self.descriptor.with_metadata(metadata);
        self
    }

    pub fn with_method(self, name: MethodName, metadata: DiscoveryMetadata) -> Result<Self, BindingError> {
        self.bind_method(name, metadata, Vec::new())
    }

    /// Explicit subjects replace every layout-derived route for this method.
    pub fn with_method_options(self, name: MethodName, options: MethodOptions) -> Result<Self, BindingError> {
        let metadata = DiscoveryMetadata::from_input(&DiscoveryMetadataInput::new(options.metadata))?;
        self.bind_method(name, metadata, options.endpoint_subjects)
    }

    fn bind_method(
        mut self,
        name: MethodName,
        metadata: DiscoveryMetadata,
        explicit: Vec<String>,
    ) -> Result<Self, BindingError> {
        if self.methods.iter().any(|method| method.name == name) {
            return Err(BindingError::DuplicateMethod(name));
        }
        let mut subjects = if explicit.is_empty() {
            self.derive_subjects(&name)?
        } else {
            explicit
                .into_iter()
                .map(EndpointSubject::literal)
                .collect::<Result<Vec<_>, _>>()?
        };
        // Use a stable order for discovery names only, never to select a publish route.
        subjects.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        subjects.dedup();
        for subject in &subjects {
            if !self.claimed.insert(subject.clone()) {
                return Err(BindingError::Collision(subject.clone()));
            }
        }
        self.methods.push(MethodBinding {
            name,
            subjects,
            metadata,
        });
        Ok(self)
    }

    fn derive_subjects(&self, name: &MethodName) -> Result<Vec<EndpointSubject>, BindingError> {
        let mut subjects = Vec::new();
        let layouts = &self.policy.subject_layouts;
        if layouts.is_empty()
            || layouts.iter().any(|layout| {
                matches!(
                    layout.as_known(),
                    Some(SubjectLayout::Unspecified | SubjectLayout::PrefixServiceMethod)
                )
            })
        {
            let prefix = match self.subject_prefix() {
                Some(prefix) => EndpointPrefix::Configured(prefix.clone()),
                None => EndpointPrefix::Package(self.package.clone().ok_or(BindingError::MissingPrefix)?),
            };
            subjects.push(EndpointSubject::prefix_service_method(prefix, self.name(), name)?);
        }
        if layouts
            .iter()
            .any(|layout| layout.as_known() == Some(SubjectLayout::PackageMethod))
        {
            let package = self.package.as_ref().ok_or(BindingError::MissingPackage)?;
            subjects.push(EndpointSubject::literal(format!("{package}.{name}"))?);
        }
        Ok(subjects)
    }

    pub fn descriptor(&self) -> &ServiceDescriptor {
        &self.descriptor
    }

    pub fn name(&self) -> &ServiceName {
        self.descriptor.name()
    }

    pub const fn version(&self) -> &ServiceVersion {
        self.descriptor.version()
    }

    pub fn description(&self) -> Option<&str> {
        self.descriptor.description()
    }

    pub const fn metadata(&self) -> &DiscoveryMetadata {
        self.descriptor.metadata()
    }

    /// The configured deployment prefix. In its absence, the layout uses the package.
    pub fn subject_prefix(&self) -> Option<&SubjectPrefix> {
        self.subject_prefix.as_ref()
    }

    pub fn methods(&self) -> &[MethodBinding] {
        &self.methods
    }

    /// Resolve a client destination before preparing or publishing a request.
    pub fn endpoint(&self, method: &str, selected: Option<&str>) -> Result<EndpointBinding, SelectionError> {
        self.methods
            .iter()
            .find(|candidate| candidate.name.as_str() == method)
            .ok_or_else(|| SelectionError::UnknownMethod(method.to_owned()))?
            .select(selected)
    }
}

#[cfg(test)]
mod tests;
