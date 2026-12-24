use std::time::{Duration, SystemTime};

use buffa::MessageField;
use buffa_types::google::protobuf::{Duration as WireDuration, Timestamp};
use grpc_nats_micro::ServiceFault;
use nkeys::XKey;
use trogon_credential_domain::CredentialVersion;
use trogon_std::SecretString;
use trogonai_proto::secrets::exchange::v1alpha1::{
    ResolveFailure, ResolveFailureCategory as Category, ResolveForReleaseRequest, ResolveForReleaseResponse,
    SealedAccess, VersionedStaticAccess,
};

use super::constants::STATIC_VERSION_TAG;

/// What a scripted outcome answers once a request arrives.
#[derive(Clone, Debug)]
pub(crate) enum FakeAnswer {
    Release {
        value: SecretString,
        valid_until: SystemTime,
        bundle_generation: u64,
        credential_version: Option<CredentialVersion>,
    },
    Failure {
        category: Category,
        retry_after: Option<Duration>,
    },
    InvalidArgument(String),
}

impl FakeAnswer {
    /// The reply to `request`, sealed with `service` when it releases.
    ///
    /// A requester xkey that is not a curve public key is refused with
    /// `KEY_DENIED`, as the secrets service refuses it.
    pub(crate) fn reply(
        &self,
        request: &ResolveForReleaseRequest,
        service: &XKey,
    ) -> Result<ResolveForReleaseResponse, ServiceFault> {
        match self {
            Self::Release {
                value,
                valid_until,
                bundle_generation,
                credential_version,
            } => Ok(released(
                request,
                service,
                value,
                *valid_until,
                *bundle_generation,
                *credential_version,
            )),
            Self::Failure { category, retry_after } => Ok(failure(*category, *retry_after)),
            Self::InvalidArgument(message) => Err(ServiceFault::invalid_argument(message.clone())),
        }
    }
}

fn released(
    request: &ResolveForReleaseRequest,
    service: &XKey,
    value: &SecretString,
    valid_until: SystemTime,
    bundle_generation: u64,
    credential_version: Option<CredentialVersion>,
) -> ResolveForReleaseResponse {
    let Ok(requester) = XKey::from_public_key(&request.requester_xkey.public_key) else {
        return failure(Category::RESOLVE_FAILURE_CATEGORY_KEY_DENIED, None);
    };
    let frame;
    let plaintext = if let Some(version) = credential_version {
        frame = [
            STATIC_VERSION_TAG,
            &version.get().to_be_bytes(),
            value.as_str().as_bytes(),
        ]
        .concat();
        frame.as_slice()
    } else {
        value.as_str().as_bytes()
    };
    let access = SealedAccess {
        xkey_sealed_value: service.seal(plaintext, &requester).unwrap_or_default(),
        bundle_generation,
        delivery_profile: None,
        valid_until: MessageField::some(Timestamp::from(valid_until)),
    };
    let result = if credential_version.is_some() {
        VersionedStaticAccess {
            access: MessageField::some(access),
        }
        .into()
    } else {
        access.into()
    };
    ResolveForReleaseResponse { result }
}

fn failure(category: Category, retry_after: Option<Duration>) -> ResolveForReleaseResponse {
    ResolveForReleaseResponse {
        result: ResolveFailure {
            category: category.into(),
            retry_after: retry_after.map(WireDuration::from).into(),
        }
        .into(),
    }
}
