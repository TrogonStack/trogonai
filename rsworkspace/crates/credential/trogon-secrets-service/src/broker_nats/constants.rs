pub(super) const ACQUIRE_SUBJECT: &str = "*.secrets-broker.v1.service.*.CredentialBrokerService.AcquireCredential";

pub(super) const GET_SUBJECT: &str = "*.secrets-broker.v1.service.*.CredentialBrokerService.GetCredentialAcquisition";

pub(super) const MAX_SEALED_REPLY_BYTES: usize = 131_072;
