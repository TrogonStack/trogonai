use trogonai_board_threads_proto::threads::v1::{
    __buffa::oneof::attachment::Source, Attachment, AttachmentAvailability, ProviderSource,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::{
    __buffa::oneof::provider_file_ref::Kind, DeclaredFile, GitHubReleaseAssetRef, ProviderFileRef, ProviderLocation,
    SlackFileRef,
};

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionRef;

use super::valid_provider_attachment;

fn slack_ref() -> Kind {
    slack("T0123", "F0123")
}

fn slack(team_id: &str, file_id: &str) -> Kind {
    Kind::SlackFile(Box::new(SlackFileRef {
        team_id: team_id.to_owned(),
        file_id: file_id.to_owned(),
        provider_revision: None,
    }))
}

fn release_asset(installation_id: u64, repository_id: u64, asset_id: u64, owner: &str, repo: &str) -> Kind {
    Kind::GithubReleaseAsset(Box::new(GitHubReleaseAssetRef {
        installation_id,
        repository_id,
        asset_id,
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        provider_revision: None,
    }))
}

fn file(kind: Kind) -> Attachment {
    Attachment {
        id: format!("att_{}", uuid::Uuid::from_u128(1)),
        name: "report.pdf".to_owned(),
        content_type: "application/pdf".to_owned(),
        size: 2048,
        source: Some(Source::Provider(Box::new(ProviderSource {
            r#ref: ProviderFileRef { kind: Some(kind) }.into(),
            location: ProviderLocation {
                download_url: "https://files.example.com/report.pdf".to_owned(),
            }
            .into(),
            connection: Default::default(),
            declared: DeclaredFile {
                file_name: "report.pdf".to_owned(),
                media_type: Some("application/pdf".to_owned()),
                declared_size: Some(2048),
            }
            .into(),
            ..Default::default()
        }))),
        availability: Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into()),
        ..Default::default()
    }
}

fn declared(file_name: &str, media_type: Option<&str>) -> DeclaredFile {
    DeclaredFile {
        file_name: file_name.to_owned(),
        media_type: media_type.map(str::to_owned),
        declared_size: Some(2048),
    }
}

fn with_source(change: impl FnOnce(&mut ProviderSource)) -> Attachment {
    let mut attachment = file(slack_ref());
    let Some(Source::Provider(source)) = attachment.source.as_mut() else {
        unreachable!();
    };
    change(source);
    attachment
}

#[test]
fn accepts_a_pending_reference_for_each_provider_kind() {
    assert!(valid_provider_attachment(&file(slack_ref())));
    assert!(valid_provider_attachment(&file(release_asset(
        12345, 987654321, 4401, "acme", "platform"
    ))));
    let mut undeclared = with_source(|source| {
        source.location = Default::default();
        source.declared = DeclaredFile {
            file_name: "report.pdf".to_owned(),
            media_type: None,
            declared_size: None,
        }
        .into();
    });
    undeclared.size = 0;
    assert!(
        valid_provider_attachment(&undeclared),
        "the location and the declared media type and size are optional"
    );
}

#[test]
fn rejects_references_that_name_no_file_or_break_the_bounds() {
    let invalid = [
        Attachment {
            source: None,
            ..file(slack_ref())
        },
        Attachment {
            availability: Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE.into()),
            ..file(slack_ref())
        },
        Attachment {
            availability: None,
            ..file(slack_ref())
        },
        Attachment {
            id: "short".to_owned(),
            ..file(slack_ref())
        },
        Attachment {
            name: String::new(),
            ..file(slack_ref())
        },
        Attachment {
            content_type: String::new(),
            ..file(slack_ref())
        },
        with_source(|source| source.r#ref = ProviderFileRef { kind: None }.into()),
        with_source(|source| source.declared = declared("other.pdf", Some("application/pdf")).into()),
        with_source(|source| source.declared = declared("report.pdf", Some("")).into()),
        Attachment {
            size: 4096,
            ..file(slack_ref())
        },
        with_source(|source| {
            source.declared = DeclaredFile {
                declared_size: None,
                ..declared("report.pdf", Some("application/pdf"))
            }
            .into()
        }),
        with_source(|source| {
            source.connection = ConnectionRef::default().into();
        }),
        with_source(|source| {
            source.location = ProviderLocation {
                download_url: format!("https://files.example.com/{}", "u".repeat(2048)),
            }
            .into();
        }),
        file(slack("T0123", "")),
        file(slack("T0123", &"F".repeat(129))),
        file(slack("", "F0123")),
        file(slack(&"T".repeat(129), "F0123")),
        file(release_asset(0, 987654321, 4401, "acme", "platform")),
        file(release_asset(12345, 0, 4401, "acme", "platform")),
        file(release_asset(12345, 987654321, 0, "acme", "platform")),
        file(release_asset(12345, 987654321, 4401, "", "platform")),
        file(release_asset(12345, 987654321, 4401, "acme", &"r".repeat(129))),
    ];
    let unsafe_locations = [
        "http://files.example.com/report.pdf",
        "files.example.com/report.pdf",
        "/report.pdf",
        "file:///etc/passwd",
        "https://user:secret@files.example.com/report.pdf",
        "https:///report.pdf",
        "https:\\\\files.example.com/report.pdf",
        "HTTPS://files.example.com/report.pdf",
        " https://files.example.com/report.pdf",
    ]
    .map(|url| {
        with_source(|source| {
            source.location = ProviderLocation {
                download_url: url.to_owned(),
            }
            .into();
        })
    });
    for attachment in invalid.into_iter().chain(unsafe_locations) {
        assert!(!valid_provider_attachment(&attachment), "{attachment:?}");
    }
}
