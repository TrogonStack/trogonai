use trogonai_proto::board::threads::v1::{
    __buffa::oneof::{attachment::Source, git_hub_user_attachment_ref::Container, provider_file_ref::Kind},
    Attachment, AttachmentAvailability, DeclaredFile, GitHubReleaseAssetRef, GitHubUserAttachmentRef, ProviderFileRef,
    ProviderLocation, ProviderSource, SlackFileRef,
};

use super::valid_provider_attachment;

fn slack_ref() -> Kind {
    Kind::Slack(Box::new(SlackFileRef {
        team_id: Some("T0123".to_owned()),
        file_id: "F0123".to_owned(),
    }))
}

fn file(kind: Kind) -> Attachment {
    Attachment {
        id: "AbCdEfGhIjKlMnOpQrSt-_".to_owned(),
        name: "report.pdf".to_owned(),
        content_type: "application/pdf".to_owned(),
        size: 2048,
        source: Some(Source::Provider(Box::new(ProviderSource {
            r#ref: ProviderFileRef { kind: Some(kind) }.into(),
            location: ProviderLocation {
                url: "https://files.example.com/report.pdf".to_owned(),
            }
            .into(),
            connection: Default::default(),
            declared: DeclaredFile {
                file_name: "report.pdf".to_owned(),
                media_type: Some("application/pdf".to_owned()),
                declared_size: Some(2048),
            }
            .into(),
        }))),
        availability: Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into()),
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
    assert!(valid_provider_attachment(&file(Kind::GithubReleaseAsset(Box::new(
        GitHubReleaseAssetRef {
            installation_id: Some(12345),
            repository_id: 987654321,
            asset_id: 4401,
        }
    )))));
    for container in [Container::IssueNumber(17), Container::CommentId(555001)] {
        assert!(valid_provider_attachment(&file(Kind::GithubUserAttachment(Box::new(
            GitHubUserAttachmentRef {
                installation_id: None,
                repository_id: 987654321,
                asset_uuid: "asset-0f1e2d3c".to_owned(),
                container: Some(container),
            }
        )))));
    }
    assert!(
        valid_provider_attachment(&with_source(|source| {
            source.location = Default::default();
            source.declared = DeclaredFile {
                file_name: "report.pdf".to_owned(),
                media_type: None,
                declared_size: None,
            }
            .into();
        })),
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
        with_source(|source| {
            source.location = ProviderLocation {
                url: format!("https://files.example.com/{}", "u".repeat(4000)),
            }
            .into();
        }),
        file(Kind::Slack(Box::new(SlackFileRef {
            team_id: Some("T0123".to_owned()),
            file_id: String::new(),
        }))),
        file(Kind::Slack(Box::new(SlackFileRef {
            team_id: Some("T0123".to_owned()),
            file_id: "F".repeat(257),
        }))),
        file(Kind::Slack(Box::new(SlackFileRef {
            team_id: Some(String::new()),
            file_id: "F0123".to_owned(),
        }))),
        file(Kind::GithubReleaseAsset(Box::new(GitHubReleaseAssetRef {
            installation_id: None,
            repository_id: 987654321,
            asset_id: 0,
        }))),
        file(Kind::GithubReleaseAsset(Box::new(GitHubReleaseAssetRef {
            installation_id: None,
            repository_id: 0,
            asset_id: 4401,
        }))),
        file(Kind::GithubUserAttachment(Box::new(GitHubUserAttachmentRef {
            installation_id: None,
            repository_id: 987654321,
            asset_uuid: "asset-0f1e2d3c".to_owned(),
            container: None,
        }))),
        file(Kind::GithubUserAttachment(Box::new(GitHubUserAttachmentRef {
            installation_id: None,
            repository_id: 987654321,
            asset_uuid: String::new(),
            container: Some(Container::IssueNumber(17)),
        }))),
    ];
    for attachment in invalid {
        assert!(!valid_provider_attachment(&attachment), "{attachment:?}");
    }
}
