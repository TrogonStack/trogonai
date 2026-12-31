use std::fmt;

use trogonai_credential_broker_proto::material::v1alpha1 as material_v1;
use zeroize::Zeroizing;

/// A replacement intent and its sealed `StaticCredentialSubmission`.
///
/// The ciphertext is redacted from `Debug` and zeroized on drop. Convert into
/// the transport request only at the protected ingress boundary.
pub struct SealedStaticReplacement {
    pub(crate) intent: material_v1::ReplaceStaticCredentialIntent,
    pub(crate) ciphertext: Zeroizing<Vec<u8>>,
}

impl SealedStaticReplacement {
    /// The exact outer intent repeated inside the sealed submission.
    pub const fn intent(&self) -> &material_v1::ReplaceStaticCredentialIntent {
        &self.intent
    }

    /// Ciphertext length, for admission and bounds checks.
    pub fn ciphertext_len(&self) -> usize {
        self.ciphertext.len()
    }

    /// Builds the protected custody request without exposing plaintext.
    ///
    /// The generated protobuf request has derived `Debug` that prints the
    /// ciphertext. Keep the returned request out of logs and debug output.
    pub fn into_request(self) -> material_v1::ReplaceStaticCredentialRequest {
        let Self { intent, ciphertext } = self;
        material_v1::ReplaceStaticCredentialRequest {
            intent: intent.into(),
            xkey_sealed_submission: ciphertext.to_vec(),
        }
    }
}

impl fmt::Debug for SealedStaticReplacement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedStaticReplacement")
            .field("intent", &self.intent)
            .field("xkey_sealed_submission", &"<redacted>")
            .finish()
    }
}
