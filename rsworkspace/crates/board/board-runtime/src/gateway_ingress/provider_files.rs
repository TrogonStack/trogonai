//! A file a provider hosts for an imported message, kept as a Board
//! attachment that holds the reference only.
//!
//! Board never downloads the bytes and holds no provider credentials. The
//! attachment is recorded as pending, so a later process can resolve the
//! reference with the provider's own access.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use trogonai_proto::board::threads::v1::{
    __buffa::oneof::attachment::Source, Attachment, AttachmentAvailability, ProviderSource,
};
use trogonai_proto::files::types_v1alpha1::{
    __buffa::oneof::provider_file_ref::Kind, DeclaredFile, ProviderFileRef, ProviderLocation,
};

use super::constants::{PROVIDER_FILE_MEDIA_TYPE, PROVIDER_FILE_NAME};
use crate::constants::{MAX_PROVIDER_FILE_MEDIA_TYPE, MAX_PROVIDER_FILE_NAME, MAX_PROVIDER_FILE_URL};

/// What a source event says about one provider file.
pub(super) struct ProviderFile<'a> {
    /// The provider's ids for the file.
    pub(super) kind: Kind,
    /// Where the source event said the provider serves the file.
    pub(super) url: Option<&'a str>,
    pub(super) file_name: &'a str,
    pub(super) media_type: Option<&'a str>,
    pub(super) size: Option<u64>,
}

impl ProviderFile<'_> {
    /// The pending attachment for this file in the message `message`. The id
    /// is a digest of both, so a retried import records the same attachment
    /// and the same file shared by two messages gets one attachment in each.
    pub(super) fn attachment(self, message: &str, identity: &str) -> Attachment {
        let file_name = Some(truncate(self.file_name, MAX_PROVIDER_FILE_NAME))
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| PROVIDER_FILE_NAME.to_owned());
        let media_type = self
            .media_type
            .filter(|media_type| !media_type.is_empty())
            .map(|media_type| truncate(media_type, MAX_PROVIDER_FILE_MEDIA_TYPE));
        let location = self
            .url
            .filter(|url| url.starts_with("https://") && url.encode_utf16().count() <= MAX_PROVIDER_FILE_URL)
            .map(|url| ProviderLocation {
                download_url: url.to_owned(),
            });
        Attachment {
            id: attachment_id(message, identity),
            name: file_name.clone(),
            content_type: media_type
                .clone()
                .unwrap_or_else(|| PROVIDER_FILE_MEDIA_TYPE.to_owned()),
            size: self.size.unwrap_or_default(),
            source: Some(Source::Provider(Box::new(ProviderSource {
                r#ref: ProviderFileRef { kind: Some(self.kind) }.into(),
                location: location.into(),
                connection: Default::default(),
                declared: DeclaredFile {
                    file_name,
                    media_type,
                    declared_size: self.size,
                }
                .into(),
            }))),
            availability: Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into()),
        }
    }
}

/// A Board attachment id (22 URL-safe characters, like an upload's) derived
/// from the message and the provider's identity for the file.
fn attachment_id(message: &str, identity: &str) -> String {
    let digest = Sha256::new()
        .chain_update(message.as_bytes())
        .chain_update([0])
        .chain_update(identity.as_bytes())
        .finalize();
    let mut id = URL_SAFE_NO_PAD.encode(digest);
    id.truncate(22);
    id
}

fn truncate(value: &str, max: usize) -> String {
    let mut out = String::new();
    let mut units = 0;
    for ch in value.chars().filter(|ch| *ch != '\0') {
        units += ch.len_utf16();
        if units > max {
            break;
        }
        out.push(ch);
    }
    out
}
