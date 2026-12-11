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

fn github(installation_id: u64, asset_id: u64, owner: &str, repo: &str, revision: Option<&str>) -> ProviderFileRef {
    ProviderFileRef::GitHubReleaseAsset(
        GitHubReleaseAssetRef::new(installation_id, 2, asset_id, owner, repo, revision.map(str::to_owned)).unwrap(),
    )
}

fn slack(revision: Option<&str>) -> ProviderFileRef {
    ProviderFileRef::SlackFile(SlackFileRef::new("T1", "F1", revision.map(str::to_owned)).unwrap())
}

#[test]
fn github_identity_ignores_only_the_locators() {
    let asset = github(1, 3, "owner", "repo", Some("r1"));
    assert!(asset.same_identity(&github(1, 3, "renamed-owner", "renamed-repo", Some("r1"))));
    assert!(!asset.same_identity(&github(9, 3, "owner", "repo", Some("r1"))));
    assert!(!asset.same_identity(&github(1, 9, "owner", "repo", Some("r1"))));
    assert!(!asset.same_identity(&github(1, 3, "owner", "repo", Some("r2"))));
    assert!(!asset.same_identity(&github(1, 3, "owner", "repo", None)));
}

#[test]
fn slack_identity_includes_the_revision() {
    assert!(slack(None).same_identity(&slack(None)));
    assert!(slack(Some("r1")).same_identity(&slack(Some("r1"))));
    assert!(!slack(Some("r1")).same_identity(&slack(None)));
    assert!(!slack(None).same_identity(&slack(Some("r1"))));
}
