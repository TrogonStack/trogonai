use bytes::Bytes;
use trogon_files_domain::domain::{
    ConnectionResourceName, DeclaredFile, FetchFailureReason, FileImportId, ProviderFileRef, SlackFileRef,
    TenantAccount,
};

use super::*;

fn request() -> FetchRequest {
    let provider_ref = ProviderFileRef::SlackFile(SlackFileRef::new("T1", "F1", None).unwrap());
    FetchRequest {
        file_import_id: FileImportId::derive(&TenantAccount::new("acme").unwrap(), &provider_ref),
        provider_ref,
        location_hint: None,
        connection: ConnectionResourceName::new("p1", "c1").unwrap(),
        declared: DeclaredFile::new("a.txt", None, None).unwrap(),
        max_bytes: 1024,
    }
}

fn file(body: &'static str) -> FetchedFile {
    FetchedFile {
        bytes: Bytes::from_static(body.as_bytes()),
        media_type: None,
        announced_size: None,
        announced_digest: None,
    }
}

#[tokio::test]
async fn unregistered_imports_are_not_found() {
    let error = FakeFetcher::new().fetch(&request()).await.unwrap_err();
    assert_eq!(error.reason().reason(), FetchFailureReason::NotFound);
    assert!(matches!(error, FetchError::Final { .. }));
}

#[tokio::test]
async fn answers_play_in_order_and_the_last_repeats() {
    let fetcher = FakeFetcher::new();
    let request = request();
    let transient = FetchError::Transient {
        reason: RecordableFailureReason::new(FetchFailureReason::ProviderUnavailable).unwrap(),
        detail: "503".to_owned(),
    };
    fetcher.answer(&request.file_import_id, Err(transient.clone()));
    fetcher.answer(&request.file_import_id, Ok(file("hello")));

    assert_eq!(fetcher.fetch(&request).await, Err(transient));
    assert_eq!(fetcher.fetch(&request).await, Ok(file("hello")));
    assert_eq!(fetcher.fetch(&request).await, Ok(file("hello")));
}
