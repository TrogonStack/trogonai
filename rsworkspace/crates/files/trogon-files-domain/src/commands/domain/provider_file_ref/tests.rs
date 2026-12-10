use super::*;

#[test]
fn slack_refs_roundtrip_through_proto() {
    let reference = ProviderFileRef::SlackFile(SlackFileRef::new("T1", "F1", Some("r1".to_string())).unwrap());
    assert_eq!(ProviderFileRef::try_from(&reference.to_proto()).unwrap(), reference);
}

#[test]
fn github_refs_roundtrip_through_proto() {
    let reference =
        ProviderFileRef::GitHubReleaseAsset(GitHubReleaseAssetRef::new(1, 2, 3, "octo", "repo", None).unwrap());
    assert_eq!(ProviderFileRef::try_from(&reference.to_proto()).unwrap(), reference);
}

#[test]
fn refs_without_a_kind_are_refused() {
    assert_eq!(
        ProviderFileRef::try_from(&types::ProviderFileRef::default()),
        Err(ProviderFileRefError::MissingKind)
    );
}

#[test]
fn github_ids_must_be_non_zero() {
    assert_eq!(
        GitHubReleaseAssetRef::new(1, 0, 3, "octo", "repo", None),
        Err(ProviderFileRefError::ZeroId {
            field: "github_release_asset.repository_id"
        })
    );
}

#[test]
fn slack_ids_must_be_present() {
    assert!(matches!(
        SlackFileRef::new("", "F1", None),
        Err(ProviderFileRefError::Text(TextFieldError::Empty { .. }))
    ));
}
