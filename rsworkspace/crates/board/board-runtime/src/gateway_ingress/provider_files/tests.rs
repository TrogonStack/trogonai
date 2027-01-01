use trogonai_board_threads_proto::threads::v1::{__buffa::oneof::attachment::Source, Attachment, ProviderSource};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::{
    __buffa::oneof::provider_file_ref::Kind, SlackFileRef,
};

use super::ProviderFile;
use crate::connector_import::valid_provider_attachment;
use crate::gateway_ingress::constants::PROVIDER_FILE_MEDIA_TYPE;

fn attachment(url: Option<&str>, media_type: Option<&str>) -> Attachment {
    ProviderFile {
        kind: Kind::SlackFile(Box::new(SlackFileRef {
            team_id: "T0123".to_owned(),
            file_id: "F0123".to_owned(),
            provider_revision: None,
        })),
        url,
        file_name: "report.pdf",
        media_type,
        size: Some(2048),
    }
    .attachment("message", "F0123")
}

fn source(attachment: &Attachment) -> &ProviderSource {
    let Some(Source::Provider(source)) = &attachment.source else {
        panic!("expected a provider attachment: {attachment:?}");
    };
    source
}

#[test]
fn an_https_location_is_kept() {
    let file = attachment(Some("https://files.example.com/report.pdf"), Some("application/pdf"));
    assert_eq!(
        source(&file)
            .location
            .as_option()
            .map(|location| location.download_url.as_str()),
        Some("https://files.example.com/report.pdf")
    );
    assert!(valid_provider_attachment(&file));
}

#[test]
fn a_location_connector_import_would_reject_is_dropped() {
    for url in [
        "https:///report.pdf",
        "https://\\\\files.example.com/report.pdf",
        "https://user:secret@files.example.com/report.pdf",
        "https://files.example.com/a report.pdf",
        "https://files.example.com/report\u{7}.pdf",
        "http://files.example.com/report.pdf",
    ] {
        let file = attachment(Some(url), Some("application/pdf"));
        assert!(!source(&file).location.is_set(), "{url}");
        assert!(valid_provider_attachment(&file), "{url}");
    }
}

#[test]
fn a_media_type_empty_after_truncation_is_dropped() {
    let file = attachment(None, Some("\0\0"));
    assert_eq!(file.content_type, PROVIDER_FILE_MEDIA_TYPE);
    assert_eq!(source(&file).declared.as_option().unwrap().media_type, None);
    assert!(valid_provider_attachment(&file));
}
