use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemorySecretStore};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{Mode, PrivateDirHandle};

use super::*;

const SERVER: &str = "example";
const ENDPOINT: &str = "https://mcp.example/a";

/// A credential store that gives up on the caller the moment it is read.
///
/// Cancellation between the lock and the write has no other way in: the
/// caller holds the lock by then, and every step after it is this store's.
struct StopsWhenRead {
    cancel: CancelToken,
}

#[async_trait]
impl SecretStore for StopsWhenRead {
    fn backend_label(&self) -> &str {
        "stops-when-read"
    }

    async fn load(&self, _key: &str) -> Result<Option<String>, SecretError> {
        self.cancel.cancel();
        Ok(None)
    }

    async fn store(&self, _key: &str, _value: &str) -> Result<(), SecretError> {
        Ok(())
    }

    async fn delete(&self, _key: &str) -> Result<(), SecretError> {
        Ok(())
    }
}

struct HeldSecretStore {
    inner: MemorySecretStore,
    entered: std::sync::mpsc::Sender<()>,
    released: Mutex<bool>,
    wake: Condvar,
}

#[async_trait]
impl SecretStore for HeldSecretStore {
    fn backend_label(&self) -> &str {
        "held-local-fixture"
    }

    async fn load(&self, key: &str) -> Result<Option<String>, SecretError> {
        self.inner.load(key).await
    }

    async fn store(&self, key: &str, value: &str) -> Result<(), SecretError> {
        self.entered.send(()).unwrap();
        {
            let (released, _) = self
                .wake
                .wait_timeout_while(self.released.lock().unwrap(), Duration::from_secs(5), |released| {
                    !*released
                })
                .unwrap();
            assert!(*released, "the test releases the durable write");
        }
        self.inner.store(key, value).await
    }

    async fn delete(&self, key: &str) -> Result<(), SecretError> {
        self.inner.delete(key).await
    }
}

#[test]
fn retirement_waits_for_an_admitted_durable_write_before_signalling() {
    let home = MemoryPrivateDir::new();
    let publication = CredentialPublication::default();
    let (entered, writing) = std::sync::mpsc::channel();
    let secrets = Arc::new(HeldSecretStore {
        inner: MemorySecretStore::new(),
        entered,
        released: Mutex::new(false),
        wake: Condvar::new(),
    });
    let store = store(&home, secrets.clone()).with_publication(publication.clone());
    let writer = std::thread::spawn(move || {
        block_on(store.save(
            SERVER,
            &credentials("https://issuer.example", "synthetic-current"),
            &CancelToken::new(),
        ))
    });
    writing.recv_timeout(Duration::from_secs(5)).unwrap();
    let retiring = publication.clone();
    let retirement = std::thread::spawn(move || retiring.retire());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !matches!(*publication.0.state.lock().unwrap(), PublicationState::Retiring) {
        assert!(
            std::time::Instant::now() < deadline,
            "retirement must reach the admitted writer"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!publication.retirement_flag().load(Ordering::Acquire));
    assert!(!retirement.is_finished());
    *secrets.released.lock().unwrap() = true;
    secrets.wake.notify_all();
    writer.join().unwrap().unwrap();
    retirement.join().unwrap();
    assert!(publication.retirement_flag().load(Ordering::Acquire));
    assert!(
        block_on(secrets.inner.load(Profile::MCP_CREDENTIALS_FILE))
            .unwrap()
            .unwrap()
            .contains("synthetic-current")
    );
    assert!(matches!(publication.acquire(), Err(StoreError::Cancelled)));
}

fn store(home: &Arc<MemoryPrivateDir>, secrets: Arc<dyn SecretStore>) -> CredentialStore {
    let clock = FixedClock::new();
    let timer = Arc::new(FixedTimer::on(clock.clone()));
    CredentialStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        secrets,
        Arc::new(clock) as Arc<dyn Clock>,
        timer as Arc<dyn Timer>,
    )
}

fn on_file(home: &Arc<MemoryPrivateDir>) -> CredentialStore {
    store(home, Arc::new(MemorySecretStore::new().disabled()))
}

fn credentials(issuer: &str, token: &str) -> Credentials {
    Credentials {
        endpoint: ENDPOINT.to_owned(),
        resource: "https://mcp.example/".to_owned(),
        issuer: issuer.to_owned(),
        client_id: Some("client".to_owned()),
        client_secret: None,
        access_token: Credential::new(token).expect("a non-empty token"),
        refresh_token: Some(Credential::new("refresh").expect("a non-empty token")),
        scope: "read".to_owned(),
        token_type: "Bearer".to_owned(),
        token_endpoint_auth_method: "none".to_owned(),
        expires_at_ms: 123,
        authorization_endpoint: Some("https://issuer.example/authorize".to_owned()),
        token_endpoint: "https://issuer.example/token".to_owned(),
        revocation_endpoint: None,
    }
}

const fn query() -> CredentialQuery<'static> {
    CredentialQuery {
        server_identity: SERVER,
        endpoint: ENDPOINT,
        resource: None,
        issuer: None,
    }
}

fn credentials_dir(home: &Arc<MemoryPrivateDir>) -> Arc<MemoryPrivateDir> {
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::MCP_CREDENTIALS_DIR, Mode::PRIVATE_DIR)
}

/// What the profile file holds, without making the directories to find out.
///
/// [`MemoryPrivateDir::put_dir`] replaces what is there, so a test that
/// looks at the store after a write cannot reach it that way.
fn stored_file(home: &Arc<MemoryPrivateDir>) -> Option<Vec<u8>> {
    let profile = block_on(home.open_child_dir(&leaf(Profile::DIR_NAME))).expect("a readable home")?;
    let directory =
        block_on(profile.open_child_dir(&leaf(Profile::MCP_CREDENTIALS_DIR))).expect("a readable profile")?;
    let file =
        block_on(directory.open_child_file(&leaf(Profile::MCP_CREDENTIALS_FILE))).expect("a readable directory")?;
    Some(block_on(file.read_all(MAX_STORE_BYTES)).expect("a readable file"))
}

fn leaf(name: &str) -> LeafName {
    LeafName::new(name).expect("a test name is one name")
}

#[test]
fn where_credentials_go_is_what_the_host_credential_store_says() {
    assert_eq!(StorageBackend::of(&MemorySecretStore::new()), StorageBackend::Keychain);
    assert_eq!(
        StorageBackend::of(&MemorySecretStore::new().disabled()),
        StorageBackend::ProfileFile
    );
}

#[test]
fn a_file_left_where_the_store_is_kept_elsewhere_is_migrated_rather_than_read() {
    assert_eq!(
        read_decision(StorageBackend::ProfileFile, true),
        ReadDecision::UseProfileFile
    );
    assert_eq!(
        read_decision(StorageBackend::ProfileFile, false),
        ReadDecision::UseProfileFile
    );
    assert_eq!(
        read_decision(StorageBackend::Keychain, true),
        ReadDecision::MigrateProfileFile
    );
    assert_eq!(
        read_decision(StorageBackend::Keychain, false),
        ReadDecision::ReadKeychain
    );
}

#[test]
fn a_credential_saved_is_the_credential_read_back() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let saved = credentials("https://issuer.example", "secret-one");

    block_on(store.save(SERVER, &saved, &CancelToken::new())).expect("a writable home");

    assert_eq!(
        block_on(store.load(query(), &CancelToken::new())).expect("a readable store"),
        Some(saved)
    );
}

#[test]
fn nobody_who_has_never_authorized_has_a_credential() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);

    assert_eq!(
        block_on(store.load(query(), &CancelToken::new())).expect("no store is not a failure"),
        None
    );
    assert!(home.names().is_empty(), "reading made a directory");
}

#[test]
fn saving_the_same_identity_again_replaces_it_rather_than_adding_one() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let cancel = CancelToken::new();

    block_on(store.save(SERVER, &credentials("https://issuer.example", "old"), &cancel)).expect("a writable home");
    let renewed = credentials("https://issuer.example", "new");
    block_on(store.save(SERVER, &renewed, &cancel)).expect("a writable home");

    assert_eq!(
        block_on(store.load(query(), &cancel)).expect("a readable store"),
        Some(renewed)
    );
}

#[test]
fn the_same_server_at_a_different_issuer_is_a_second_credential() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let cancel = CancelToken::new();

    block_on(store.save(SERVER, &credentials("https://one.example", "one"), &cancel)).expect("a writable home");
    block_on(store.save(SERVER, &credentials("https://two.example", "two"), &cancel)).expect("a writable home");

    let wanted = CredentialQuery {
        issuer: Some("https://two.example"),
        ..query()
    };
    assert_eq!(
        block_on(store.load(wanted, &cancel))
            .expect("a readable store")
            .map(|found| found.access_token),
        Credential::new("two").ok()
    );
}

#[test]
fn two_credentials_answering_the_same_question_answer_it_with_neither() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let cancel = CancelToken::new();

    block_on(store.save(SERVER, &credentials("https://one.example", "one"), &cancel)).expect("a writable home");
    block_on(store.save(SERVER, &credentials("https://two.example", "two"), &cancel)).expect("a writable home");

    assert_eq!(
        block_on(store.load(query(), &cancel)).expect("a readable store"),
        None,
        "an unpinned query picked one of two at random"
    );
}

#[test]
fn a_pinned_issuer_nothing_stored_was_issued_by_is_not_a_match() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let cancel = CancelToken::new();

    block_on(store.save(SERVER, &credentials("https://one.example", "one"), &cancel)).expect("a writable home");

    let wanted = CredentialQuery {
        issuer: Some("https://elsewhere.example"),
        ..query()
    };
    assert_eq!(block_on(store.load(wanted, &cancel)), Ok(None));
}

#[test]
fn a_credential_is_found_under_every_spelling_of_its_endpoint() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let cancel = CancelToken::new();

    block_on(store.save(SERVER, &credentials("https://issuer.example", "one"), &cancel)).expect("a writable home");

    let wanted = CredentialQuery {
        endpoint: "HTTPS://MCP.Example:443/a",
        ..query()
    };
    assert!(
        block_on(store.load(wanted, &cancel))
            .expect("a readable store")
            .is_some()
    );
}

#[test]
fn status_says_whether_a_credential_is_there() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let cancel = CancelToken::new();

    assert_eq!(block_on(store.status(query(), &cancel)), Ok(Status::Missing));
    block_on(store.save(SERVER, &credentials("https://issuer.example", "one"), &cancel)).expect("a writable home");
    assert_eq!(block_on(store.status(query(), &cancel)), Ok(Status::Authenticated));
}

#[test]
fn removing_a_credential_says_how_many_went() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let cancel = CancelToken::new();

    block_on(store.save(SERVER, &credentials("https://one.example", "one"), &cancel)).expect("a writable home");
    block_on(store.save(SERVER, &credentials("https://two.example", "two"), &cancel)).expect("a writable home");
    block_on(store.save("other", &credentials("https://one.example", "three"), &cancel)).expect("a writable home");

    assert_eq!(
        block_on(store.delete(SERVER, ENDPOINT, &cancel)),
        Ok(Removal {
            removed: 2,
            credentials: vec![
                credentials("https://one.example", "one"),
                credentials("https://two.example", "two"),
            ],
            repaired_entries: 0,
            durable: true
        })
    );
    let wanted = CredentialQuery {
        server_identity: "other",
        ..query()
    };
    assert!(
        block_on(store.load(wanted, &cancel))
            .expect("a readable store")
            .is_some(),
        "another server's credential went with it"
    );
}

#[test]
fn removing_the_last_credential_takes_the_file_with_it() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let cancel = CancelToken::new();

    block_on(store.save(SERVER, &credentials("https://issuer.example", "one"), &cancel)).expect("a writable home");
    assert!(
        block_on(store.load(query(), &cancel))
            .expect("a readable store")
            .is_some()
    );

    block_on(store.delete(SERVER, ENDPOINT, &cancel)).expect("a writable home");

    assert_eq!(block_on(store.load(query(), &cancel)).expect("a readable store"), None);
    assert_eq!(stored_file(&home), None, "an emptied store was left on disk");
}

#[test]
fn removing_what_is_not_there_removes_nothing() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);

    assert_eq!(
        block_on(store.delete(SERVER, ENDPOINT, &CancelToken::new())),
        Ok(Removal::NOTHING)
    );
}

#[test]
fn a_store_file_anybody_can_read_is_not_read() {
    let home = MemoryPrivateDir::new();
    let directory = credentials_dir(&home);
    directory.put_file(
        Profile::MCP_CREDENTIALS_FILE,
        br#"{"version":1,"credentials":[]}"#.to_vec(),
        Mode::new(0o644),
    );

    assert_eq!(
        block_on(on_file(&home).load(query(), &CancelToken::new())),
        Err(StoreError::Directory(DurableError::PermissionsUnsupported))
    );
}

#[test]
fn bytes_that_are_not_a_credential_store_are_refused() {
    assert_eq!(parse_store(b"[]"), Err(StoreError::Malformed));
    assert_eq!(
        parse_store(br#"{"version":2,"credentials":[]}"#),
        Err(StoreError::Malformed)
    );
    assert_eq!(parse_store(br#"{"version":1}"#), Err(StoreError::Malformed));
    assert_eq!(parse_store(b"not json"), Err(StoreError::Malformed));
}

#[test]
fn a_stored_entry_missing_the_token_it_is_for_is_skipped_not_fatal() {
    let whole = serialize_store(&[StoredCredential {
        server_identity: SERVER.to_owned(),
        credentials: credentials("https://issuer.example", "one"),
    }])
    .expect("a store that fits");
    let without = whole.replace(r#""access_token":"one","#, "");

    let ok = parse_store(whole.as_bytes()).expect("a complete store");
    assert_eq!(ok.entries.len(), 1);
    assert_eq!(ok.rejected_entries, 0);

    let repaired = parse_store(without.as_bytes()).expect("a store with one bad entry");
    assert!(repaired.entries.is_empty());
    assert_eq!(repaired.rejected_entries, 1);
}

#[test]
fn an_empty_required_field_skips_the_entry_rather_than_the_store() {
    let whole = serialize_store(&[StoredCredential {
        server_identity: SERVER.to_owned(),
        credentials: credentials("https://issuer.example", "one"),
    }])
    .expect("a store that fits");
    let emptied = whole.replace(r#""issuer":"https://issuer.example""#, r#""issuer":"""#);

    let repaired = parse_store(emptied.as_bytes()).expect("a store with one bad entry");
    assert!(repaired.entries.is_empty());
    assert_eq!(repaired.rejected_entries, 1);
}

#[test]
fn an_empty_scope_is_still_a_scope() {
    let json = br#"{"version":1,"credentials":[{
            "server_identity":"fixture",
            "endpoint":"https://mcp.example/service",
            "resource":"https://mcp.example/",
            "issuer":"https://issuer.example",
            "client_id":"client",
            "client_secret":null,
            "access_token":"secret",
            "refresh_token":null,
            "scope":"",
            "token_type":"Bearer",
            "token_endpoint_auth_method":"none",
            "expires_at_ms":null,
            "authorization_endpoint":"https://issuer.example/authorize",
            "token_endpoint":"https://issuer.example/token",
            "revocation_endpoint":null
        }]}"#;
    let parsed = parse_store(json).expect("empty scope and null expiry are accepted");
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].credentials.scope, "");
    assert_eq!(parsed.entries[0].credentials.expires_at_ms, i64::MAX);
}

#[test]
fn saving_over_a_corrupt_entry_reports_the_repair() {
    let home = MemoryPrivateDir::new();
    let directory = credentials_dir(&home);
    directory.put_file(
        Profile::MCP_CREDENTIALS_FILE,
        br#"{"version":1,"credentials":[{}]}"#.to_vec(),
        Mode::PRIVATE_FILE,
    );
    let store = on_file(&home);
    let cancel = CancelToken::new();

    let result = block_on(store.save(SERVER, &credentials(ENDPOINT, "replacement"), &cancel)).expect("a writable home");
    assert_eq!(result.repaired_entries, 1);

    let loaded = block_on(store.load(
        CredentialQuery {
            server_identity: SERVER,
            endpoint: ENDPOINT,
            resource: None,
            issuer: None,
        },
        &cancel,
    ))
    .expect("a readable store")
    .expect("the replacement");
    assert_eq!(loaded.access_token.expose(), "replacement");
}

#[test]
fn deleting_from_a_store_of_only_corrupt_entries_clears_the_file() {
    let home = MemoryPrivateDir::new();
    let directory = credentials_dir(&home);
    directory.put_file(
        Profile::MCP_CREDENTIALS_FILE,
        br#"{"version":1,"credentials":[{}]}"#.to_vec(),
        Mode::PRIVATE_FILE,
    );
    let store = on_file(&home);
    let cancel = CancelToken::new();

    assert_eq!(
        block_on(store.delete(SERVER, ENDPOINT, &cancel)),
        Ok(Removal {
            removed: 0,
            credentials: Vec::new(),
            repaired_entries: 1,
            durable: true,
        })
    );
    assert_eq!(stored_file(&home), None, "an emptied store was left on disk");
}

#[test]
fn a_store_is_written_in_the_order_an_older_trogonai_reads() {
    let written = serialize_store(&[StoredCredential {
        server_identity: SERVER.to_owned(),
        credentials: credentials("https://issuer.example", "one"),
    }])
    .expect("a store that fits");

    assert_eq!(
        written,
        concat!(
            r#"{"version":1,"credentials":[{"server_identity":"example","#,
            r#""endpoint":"https://mcp.example/a","resource":"https://mcp.example/","#,
            r#""issuer":"https://issuer.example","client_id":"client","#,
            r#""client_secret":null,"access_token":"one","refresh_token":"refresh","#,
            r#""scope":"read","token_type":"Bearer","token_endpoint_auth_method":"none","#,
            r#""expires_at_ms":123,"#,
            r#""authorization_endpoint":"https://issuer.example/authorize","#,
            r#""token_endpoint":"https://issuer.example/token","#,
            r#""revocation_endpoint":null}]}"#,
        )
    );
}

#[test]
fn a_host_with_a_credential_store_keeps_the_credentials_there() {
    let home = MemoryPrivateDir::new();
    let secrets = Arc::new(MemorySecretStore::new());
    let store = store(&home, Arc::clone(&secrets) as Arc<dyn SecretStore>);
    let saved = credentials("https://issuer.example", "one");

    block_on(store.save(SERVER, &saved, &CancelToken::new())).expect("a writable store");

    assert_eq!(stored_file(&home), None, "the token was written to disk as well");
    assert!(
        secrets
            .get(Profile::MCP_CREDENTIALS_FILE)
            .is_some_and(|held| held.contains(r#""access_token":"one""#))
    );
    assert_eq!(
        block_on(store.load(query(), &CancelToken::new())).expect("a readable store"),
        Some(saved)
    );
}

#[test]
fn a_file_left_by_an_older_trogonai_is_moved_into_the_credential_store() {
    let home = MemoryPrivateDir::new();
    let directory = credentials_dir(&home);
    let older = serialize_store(&[StoredCredential {
        server_identity: SERVER.to_owned(),
        credentials: credentials("https://issuer.example", "one"),
    }])
    .expect("a store that fits");
    directory.put_file(
        Profile::MCP_CREDENTIALS_FILE,
        older.clone().into_bytes(),
        Mode::PRIVATE_FILE,
    );
    let secrets = Arc::new(MemorySecretStore::new());
    let store = store(&home, Arc::clone(&secrets) as Arc<dyn SecretStore>);

    assert!(
        block_on(store.load(query(), &CancelToken::new()))
            .expect("a readable store")
            .is_some()
    );
    assert_eq!(secrets.get(Profile::MCP_CREDENTIALS_FILE), Some(older));
    assert_eq!(stored_file(&home), None, "the migrated file was left on disk");
}

#[test]
fn a_credential_store_that_refuses_the_write_says_so() {
    let home = MemoryPrivateDir::new();
    let store = store(&home, Arc::new(MemorySecretStore::new().refusing_writes()));

    assert!(matches!(
        block_on(store.save(
            SERVER,
            &credentials("https://issuer.example", "one"),
            &CancelToken::new()
        )),
        Err(StoreError::Host(SecretError::WriteFailed(_)))
    ));
}

#[test]
fn a_credential_store_that_does_not_read_back_as_what_it_was_given_is_a_failed_write() {
    let home = MemoryPrivateDir::new();
    let store = store(&home, Arc::new(MemorySecretStore::new().refusing_reads()));

    assert_eq!(
        block_on(store.save(
            SERVER,
            &credentials("https://issuer.example", "one"),
            &CancelToken::new()
        )),
        Err(StoreError::Host(SecretError::Unreadable))
    );
}

#[test]
fn a_caller_that_stops_asking_mid_write_is_not_made_to_finish() {
    let home = MemoryPrivateDir::new();
    let cancel = CancelToken::new();
    let store = store(&home, Arc::new(StopsWhenRead { cancel: cancel.clone() }));

    assert_eq!(
        block_on(store.save(SERVER, &credentials("https://issuer.example", "one"), &cancel)),
        Err(StoreError::Cancelled)
    );
}

#[test]
fn a_caller_that_has_already_given_up_never_takes_the_lock() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let cancel = CancelToken::new();
    cancel.cancel();

    assert_eq!(
        block_on(store.save(SERVER, &credentials("https://issuer.example", "one"), &cancel)),
        Err(StoreError::Locked(LockError::Cancelled))
    );
}

#[test]
fn a_store_another_trogonai_is_changing_is_not_changed_underneath_it() {
    let home = MemoryPrivateDir::new();
    let directory = credentials_dir(&home);
    directory.put_file(LOCK_FILE_NAME, Vec::new(), Mode::PRIVATE_FILE);
    directory.hold_lock(LOCK_FILE_NAME);
    let store = on_file(&home);

    assert_eq!(
        block_on(store.save(
            SERVER,
            &credentials("https://issuer.example", "one"),
            &CancelToken::new()
        )),
        Err(StoreError::Locked(LockError::Busy))
    );
}

#[test]
fn refresh_lock_identity_matches_storage_identity_without_secret_material() {
    let original = credentials(ENDPOINT, "private-access-marker");
    let base = LoginIdentity::new(SERVER, &original).unwrap().lock_name();
    let mut canonical = original.clone();
    canonical.endpoint = "HTTPS://MCP.EXAMPLE:443/a".to_owned();
    canonical.resource = "HTTPS://MCP.EXAMPLE:443/".to_owned();
    assert_eq!(base, LoginIdentity::new(SERVER, &canonical).unwrap().lock_name());
    let mut rotated = original.clone();
    rotated.access_token = Credential::new("rotated-access").unwrap();
    rotated.refresh_token = Some(Credential::new("rotated-refresh").unwrap());
    assert_eq!(base, LoginIdentity::new(SERVER, &rotated).unwrap().lock_name());
    assert_ne!(base, LoginIdentity::new("other", &original).unwrap().lock_name());
    for part in ["endpoint", "resource", "issuer"] {
        let mut different = original.clone();
        match part {
            "endpoint" => different.endpoint.push_str("/other"),
            "resource" => different.resource.push_str("/other"),
            _ => different.issuer.push_str("/other"),
        }
        assert_ne!(base, LoginIdentity::new(SERVER, &different).unwrap().lock_name());
    }
    assert!(!base.as_str().contains("private-access-marker"));
    assert!(!base.as_str().contains(SERVER));
}

#[test]
fn a_credential_that_names_no_client_is_read_back_without_one() {
    let home = MemoryPrivateDir::new();
    let store = on_file(&home);
    let saved = Credentials {
        client_id: None,
        refresh_token: None,
        authorization_endpoint: None,
        ..credentials("https://issuer.example", "workload-token")
    };

    block_on(store.save(SERVER, &saved, &CancelToken::new())).expect("a writable home");

    assert_eq!(
        block_on(store.load(query(), &CancelToken::new())).expect("a readable store"),
        Some(saved)
    );
}
