#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Protocol Buffers request/reply over NATS micro (ADR 0016).
//!
//! This is not gRPC: there is no HTTP/2, no gRPC wire framing, and no gRPC
//! library on the request/reply path. "gRPC" in the crate name is a naming
//! idiom only; transport is a NATS micro service (NATS Services / ADR-32),
//! and the wire payload is either protobuf binary or canonical proto3 JSON,
//! negotiated per `Content-Type` (see [`content_type`]).
//!
//! Build a [`ServiceBinding`] from the service and method options. [`serve`]
//! subscribes one handler per method to every distinct subject for that method.
//! Clients call [`ServiceBinding::endpoint`] with an exact subject when the
//! method has multiple subjects. Passing `None` selects the only subject of a
//! single-subject method. [`client::request`] publishes to that destination once.
//!
//! See `docs/adr/0016-protobuf-rpc-over-nats-micro-binding.md` for the full
//! binding specification this crate implements.

pub mod binding;
pub mod client;
pub mod constants;
pub mod content_type;
pub mod content_type_input;
pub mod discovery_metadata;
pub mod discovery_metadata_input;
pub mod endpoint_subject;
pub mod method_name;
pub mod method_name_input;
pub mod protobuf_package;
pub mod server;
pub mod service_error_code;
pub mod service_error_code_input;
pub mod service_fault;
pub mod service_name;
pub mod service_name_input;
pub mod service_version;
pub mod service_version_input;
pub mod status_codec;
pub mod subject_prefix;
pub mod subject_prefix_input;

pub use binding::{BindingError, EndpointBinding, MethodBinding, SelectionError, ServiceBinding, ServiceDescriptor};
pub use content_type::ContentType;
pub use content_type_input::ContentTypeInput;
pub use discovery_metadata::{DiscoveryMetadata, DiscoveryMetadataError};
pub use discovery_metadata_input::DiscoveryMetadataInput;
pub use endpoint_subject::{EndpointPrefix, EndpointSubject, EndpointSubjectError};
pub use method_name::{MethodName, MethodNameError};
pub use method_name_input::MethodNameInput;
pub use protobuf_package::{ProtobufPackage, ProtobufPackageError};
pub use server::{
    AdmittedEndpoint, EndpointHandler, MethodEndpoints, NamedAdmittedEndpoint, ServeError, answer, register, serve,
    serve_admitted, serve_named_admitted,
};
pub use service_error_code::{ServiceErrorCode, ServiceErrorCodeError};
pub use service_error_code_input::ServiceErrorCodeInput;
pub use service_fault::ServiceFault;
pub use service_name::{ServiceName, ServiceNameError};
pub use service_name_input::ServiceNameInput;
pub use service_version::{ServiceVersion, ServiceVersionError};
pub use service_version_input::ServiceVersionInput;
pub use status_codec::{EncodedReply, Outcome, ReplyError, ServiceError};
pub use subject_prefix::{SubjectPrefix, SubjectPrefixError};
pub use subject_prefix_input::SubjectPrefixInput;

pub mod endpoint_admission;
pub mod request_metadata;
pub mod server_subject_pattern;
pub use endpoint_admission::EndpointAdmission;
pub use request_metadata::RequestMetadata;
pub use server_subject_pattern::{ServerSubjectPattern, ServerSubjectPatternError};

pub mod endpoint_handler;
