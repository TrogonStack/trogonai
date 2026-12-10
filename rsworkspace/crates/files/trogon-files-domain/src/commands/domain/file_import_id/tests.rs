use super::*;
use crate::commands::domain::{GitHubReleaseAssetRef, SlackFileRef};

fn tenant(value: &str) -> TenantAccount {
    TenantAccount::new(value).unwrap()
}

fn slack(team_id: &str, file_id: &str, revision: Option<&str>) -> ProviderFileRef {
    ProviderFileRef::SlackFile(SlackFileRef::new(team_id, file_id, revision.map(str::to_string)).unwrap())
}

fn asset(installation_id: u64, owner: &str, repo: &str) -> ProviderFileRef {
    ProviderFileRef::GitHubReleaseAsset(GitHubReleaseAssetRef::new(installation_id, 20, 30, owner, repo, None).unwrap())
}

fn field(value: &[u8]) -> Vec<u8> {
    let mut out = (value.len() as u64).to_be_bytes().to_vec();
    out.extend_from_slice(value);
    out
}

#[test]
fn the_namespace_never_changes() {
    assert_eq!(FILE_IMPORT_ID_NAMESPACE.as_bytes(), b"trogonai-files-1");
}

#[test]
fn slack_canonical_name_is_pinned() {
    let expected = [
        field(b"tenant-a"),
        field(b"slack_file"),
        field(b"T1"),
        field(b"F1"),
        field(b"no_revision"),
    ]
    .concat();
    assert_eq!(canonical_name(&tenant("tenant-a"), &slack("T1", "F1", None)), expected);
    assert_eq!(
        FileImportId::derive(&tenant("tenant-a"), &slack("T1", "F1", None)).as_uuid(),
        &Uuid::new_v5(&FILE_IMPORT_ID_NAMESPACE, &expected)
    );
}

#[test]
fn github_canonical_name_is_pinned() {
    let expected = [
        field(b"tenant-a"),
        field(b"github_release_asset"),
        field(&10u64.to_be_bytes()),
        field(&20u64.to_be_bytes()),
        field(&30u64.to_be_bytes()),
        field(b"no_revision"),
    ]
    .concat();
    assert_eq!(
        canonical_name(&tenant("tenant-a"), &asset(10, "octo", "repo")),
        expected
    );
}

#[test]
fn the_same_file_in_the_same_tenant_has_one_id() {
    let first = FileImportId::derive(&tenant("tenant-a"), &slack("T1", "F1", None));
    let second = FileImportId::derive(&tenant("tenant-a"), &slack("T1", "F1", None));
    assert_eq!(first, second);
    assert_eq!(first.as_uuid().get_version_num(), 5);
}

#[test]
fn locators_do_not_change_the_id() {
    assert_eq!(
        FileImportId::derive(&tenant("tenant-a"), &asset(10, "octo", "repo")),
        FileImportId::derive(&tenant("tenant-a"), &asset(10, "renamed", "other"))
    );
}

#[test]
fn tenant_installation_revision_and_field_boundaries_change_the_id() {
    let base = FileImportId::derive(&tenant("tenant-a"), &slack("T1", "F1", None));
    assert_ne!(
        base,
        FileImportId::derive(&tenant("tenant-b"), &slack("T1", "F1", None))
    );
    assert_ne!(
        base,
        FileImportId::derive(&tenant("tenant-a"), &slack("T2", "F1", None))
    );
    assert_ne!(
        base,
        FileImportId::derive(&tenant("tenant-a"), &slack("T1", "F1", Some("r1")))
    );
    assert_ne!(
        base,
        FileImportId::derive(&tenant("tenant-a"), &slack("T1F", "1", None))
    );
    assert_ne!(
        FileImportId::derive(&tenant("tenant-a"), &asset(10, "octo", "repo")),
        FileImportId::derive(&tenant("tenant-a"), &asset(11, "octo", "repo"))
    );
}

#[test]
fn parse_accepts_only_version_5_uuids() {
    let id = FileImportId::derive(&tenant("tenant-a"), &slack("T1", "F1", None));
    assert_eq!(FileImportId::parse(id.as_str()).unwrap(), id);
    assert_eq!(FileImportId::try_from(&id.to_proto()).unwrap(), id);
    assert!(id.matches(&id.to_proto()));
    let v4 = Uuid::from_bytes([0x11; 16]).hyphenated().to_string();
    assert!(matches!(
        FileImportId::parse(&v4),
        Err(FileImportIdError::NotVersion5 { .. })
    ));
    assert!(matches!(
        FileImportId::parse("nope"),
        Err(FileImportIdError::NotUuid { .. })
    ));
}
