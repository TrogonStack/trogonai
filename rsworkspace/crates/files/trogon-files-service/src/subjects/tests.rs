use trogon_files_domain::domain::{FileImportId, ProviderFileRef, SlackFileRef, TenantAccount};

use super::*;

fn import_id() -> FileImportId {
    let tenant = TenantAccount::new("tenant-a").unwrap();
    let provider_ref = ProviderFileRef::SlackFile(SlackFileRef::new("T1", "F1", None).unwrap());
    FileImportId::derive(&tenant, &provider_ref)
}

#[test]
fn subject_round_trips_through_the_import_id() {
    let subjects = FileImportSubjects::new().unwrap();
    let id = import_id();
    let subject = subjects.subject(&id).unwrap();
    assert_eq!(subject.as_str(), format!("trogonai.files.events.imports.{id}"));
    assert_eq!(subjects.file_import_id(subject.as_str()).unwrap(), id);
}

#[test]
fn rejects_subjects_outside_the_scope() {
    let subjects = FileImportSubjects::new().unwrap();
    let id = import_id();
    for subject in [
        format!("trogonai.files.events.other.{id}"),
        "trogonai.files.events.imports".to_owned(),
        format!("trogonai.files.events.imports.{id}.extra"),
        format!("trogonai.files.events.importsX.{id}"),
    ] {
        assert!(matches!(
            subjects.file_import_id(&subject),
            Err(ParseImportSubjectError::OutsideScope { .. })
        ));
    }
}
