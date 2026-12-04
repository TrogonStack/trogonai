use futures_executor::block_on;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_host::trace::ScopeFilter;

use super::*;

const KEY: &str = Profile::API_KEY_FILE;

struct Fixture {
    home: Arc<MemoryPrivateDir>,
    store: ProfileSecretStore,
    traced: Arc<CapturingTraceSink>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_environment(MapEnvironment::new())
    }

    fn with_environment(env: MapEnvironment) -> Self {
        let home = MemoryPrivateDir::new();
        let traced = Arc::new(CapturingTraceSink::new());
        let tracer = Tracer::disabled()
            .with_scopes(ScopeFilter::configured(Some(TRACE_SCOPE)))
            .with_sink(traced.clone());
        let store = ProfileSecretStore::new(
            PrivateStore::new(Arc::clone(&home) as Arc<dyn PrivateDirHandle>),
            Arc::new(env),
            tracer,
        );
        Self { home, store, traced }
    }

    /// The profile directory, as something other than trogonai would have left it.
    fn profile(&self) -> Arc<MemoryPrivateDir> {
        self.home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
    }
}

#[test]
fn a_stored_key_comes_back_from_a_file_only_its_owner_can_read() {
    let fixture = Fixture::new();
    let profile = fixture.profile();

    block_on(fixture.store.store(KEY, "vt1-file-round-trip-value")).expect("the memory host is writable");

    assert_eq!(profile.mode_of(KEY), Some(Mode::PRIVATE_FILE));
    assert_eq!(
        block_on(fixture.store.load(KEY)).expect("the file was just written"),
        Some("vt1-file-round-trip-value".to_owned()),
    );
    assert_eq!(fixture.traced.written(), "");
}

#[test]
fn a_profile_nobody_has_written_reads_as_no_key_and_is_not_made() {
    let fixture = Fixture::new();

    assert_eq!(
        block_on(fixture.store.load(KEY)).expect("no profile is not a failure"),
        None,
    );
    assert!(
        fixture.home.names().is_empty(),
        "reading a key that is not there made a place to keep one",
    );
}

#[test]
fn a_key_file_anybody_else_can_reach_is_refused_rather_than_returned() {
    for mode in [0o640, 0o604, 0o644, 0o666] {
        let fixture = Fixture::new();
        fixture
            .profile()
            .put_file(KEY, b"vt2-secret-value".to_vec(), Mode::new(mode));

        assert_eq!(
            block_on(fixture.store.load(KEY)).err(),
            Some(SecretError::Insecure),
            "a key file at {mode:o} was handed out",
        );
        assert_eq!(fixture.traced.lines().len(), 1, "a refused key file did not say why",);
        assert!(
            fixture
                .traced
                .written()
                .contains("[stored_key] load failed step=permissions err=StoredKeyInsecure\n"),
            "got {}",
            fixture.traced.written(),
        );
    }
}

#[test]
fn a_key_file_its_owner_alone_can_reach_is_read_whatever_else_it_permits() {
    for mode in [0o600, 0o400, 0o700] {
        let fixture = Fixture::new();
        fixture
            .profile()
            .put_file(KEY, b"hand-written".to_vec(), Mode::new(mode));

        assert_eq!(
            block_on(fixture.store.load(KEY)).expect("nobody else can reach it"),
            Some("hand-written".to_owned()),
            "a key file at {mode:o} was refused",
        );
    }
}

#[test]
fn a_line_ending_is_not_part_of_a_key_and_a_file_of_them_is_no_key() {
    let fixture = Fixture::new();
    let profile = fixture.profile();

    profile.put_file(KEY, b"\nhand-edited-value\r\n".to_vec(), Mode::PRIVATE_FILE);
    assert_eq!(
        block_on(fixture.store.load(KEY)).expect("the file is private"),
        Some("hand-edited-value".to_owned()),
    );

    profile.put_file(KEY, b"\n\n".to_vec(), Mode::PRIVATE_FILE);
    assert_eq!(
        block_on(fixture.store.load(KEY)).expect("the file is private"),
        None,
        "a file holding nothing but newlines held a key",
    );
}

#[test]
fn an_empty_value_is_refused_without_reaching_the_filesystem() {
    let fixture = Fixture::new();

    assert!(matches!(
        block_on(fixture.store.store(KEY, "")),
        Err(SecretError::WriteFailed(_)),
    ));
    assert!(
        fixture.home.names().is_empty(),
        "an empty value made a profile directory to keep it in",
    );
    assert_eq!(fixture.traced.written(), "", "no step failed, so no step was named",);
}

#[test]
fn a_key_file_larger_than_the_limit_is_unreadable_rather_than_truncated() {
    let fixture = Fixture::new();
    fixture
        .profile()
        .put_file(KEY, vec![b'k'; MAX_KEY_FILE_BYTES + 1], Mode::PRIVATE_FILE);

    assert_eq!(block_on(fixture.store.load(KEY)).err(), Some(SecretError::Unreadable),);
    assert!(
        fixture
            .traced
            .written()
            .contains("load failed step=read err=TooLarge\n"),
        "got {}",
        fixture.traced.written(),
    );
}

#[test]
fn a_key_that_is_there_and_cannot_be_read_is_not_a_key_that_is_absent() {
    let fixture = Fixture::new();
    let profile = fixture.profile();
    profile.put_file(KEY, b"stored".to_vec(), Mode::PRIVATE_FILE);
    profile.faults().fail_reads();

    assert_eq!(
        block_on(fixture.store.load(KEY)).err(),
        Some(SecretError::Unreadable),
        "a key that could not be read reported as no key at all",
    );
}

#[test]
fn a_key_file_that_cannot_be_made_private_is_not_written() {
    let fixture = Fixture::new();
    let profile = fixture.profile();
    profile.faults().refuse_permissions();

    let refused = block_on(fixture.store.store(KEY, "vt3-secret-value"));

    assert!(matches!(refused, Err(SecretError::WriteFailed(_))));
    assert!(
        fixture
            .traced
            .written()
            .contains("store failed step=open_profile err=PermissionsUnsupported\n"),
        "got {}",
        fixture.traced.written(),
    );
}

#[test]
fn a_write_that_did_not_land_says_which_step_lost_it() {
    let fixture = Fixture::new();
    let profile = fixture.profile();
    profile.faults().fail_rename();

    let refused = block_on(fixture.store.store(KEY, "vt4-secret-value"));

    assert!(matches!(refused, Err(SecretError::WriteFailed(_))));
    assert!(
        fixture
            .traced
            .written()
            .contains("store failed step=replace err=NotWritten\n"),
        "got {}",
        fixture.traced.written(),
    );
    assert_eq!(profile.read(KEY), None, "half a credential was left behind");
}

#[test]
fn a_key_that_is_not_there_is_already_deleted() {
    let fixture = Fixture::new();

    block_on(fixture.store.delete(KEY)).expect("no profile means no key to remove");

    let profile = fixture.profile();
    block_on(fixture.store.delete(KEY)).expect("no key means nothing to remove");

    profile.put_file(KEY, b"stored".to_vec(), Mode::PRIVATE_FILE);
    block_on(fixture.store.delete(KEY)).expect("the key is there");
    assert_eq!(profile.read(KEY), None);
    assert_eq!(fixture.traced.written(), "");
}

#[test]
fn a_key_named_as_a_path_is_refused_rather_than_resolved() {
    let fixture = Fixture::new();
    fixture.profile();

    for key in ["../api-key", "nested/api-key", ".."] {
        assert_eq!(
            block_on(fixture.store.load(key)).err(),
            Some(SecretError::Unreadable),
            "{key} was resolved instead of refused",
        );
        assert!(matches!(
            block_on(fixture.store.store(key, "value")),
            Err(SecretError::WriteFailed(_)),
        ));
    }
}

#[test]
fn the_switch_named_for_the_keychain_turns_the_file_off_too() {
    for (value, disabled) in [
        ("1", true),
        ("true", true),
        ("TRUE", true),
        ("0", false),
        ("yes", false),
        ("", false),
    ] {
        let fixture = Fixture::with_environment(MapEnvironment::new().with(DISABLE_VARIABLE, value));
        assert_eq!(
            fixture.store.is_disabled(),
            disabled,
            "{DISABLE_VARIABLE}={value} was read the other way",
        );
    }
    assert!(
        !Fixture::new().store.is_disabled(),
        "stored credentials were off without being turned off",
    );
}

#[test]
fn the_backend_is_named_where_a_person_is_told_where_their_key_went() {
    assert_eq!(Fixture::new().store.backend_label(), "profile file");
}

#[test]
fn presence_is_missing_when_stored_credentials_are_turned_off() {
    let fixture = Fixture::with_environment(MapEnvironment::new().with(DISABLE_VARIABLE, "1"));
    fixture
        .profile()
        .put_file(KEY, b"vt5-secret-value".to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(
        block_on(fixture.store.presence(KEY)),
        SecretStorePresence::Missing,
        "a disabled store answered as if it could still be asked",
    );
}

#[test]
fn presence_is_missing_when_nothing_has_ever_been_stored() {
    let fixture = Fixture::new();

    assert_eq!(block_on(fixture.store.presence(KEY)), SecretStorePresence::Missing,);
    assert!(
        fixture.home.names().is_empty(),
        "asking about a key that is not there made a place to keep one",
    );
}

#[test]
fn presence_is_missing_when_the_profile_directory_exists_but_the_key_file_does_not() {
    let fixture = Fixture::new();
    fixture.profile();

    assert_eq!(block_on(fixture.store.presence(KEY)), SecretStorePresence::Missing,);
}

#[test]
fn presence_is_present_for_a_non_empty_key_file_only_its_owner_can_reach() {
    let fixture = Fixture::new();
    fixture
        .profile()
        .put_file(KEY, b"vt6-secret-value".to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(block_on(fixture.store.presence(KEY)), SecretStorePresence::Present,);
}

#[test]
fn presence_is_missing_for_an_empty_key_file_rather_than_present() {
    let fixture = Fixture::new();
    fixture.profile().put_file(KEY, Vec::new(), Mode::PRIVATE_FILE);

    assert_eq!(
        block_on(fixture.store.presence(KEY)),
        SecretStorePresence::Missing,
        "an empty key file was reported as a stored key",
    );
}

#[test]
fn presence_is_unavailable_for_a_key_file_anybody_else_can_reach() {
    for mode in [0o640, 0o604, 0o644, 0o666] {
        let fixture = Fixture::new();
        fixture
            .profile()
            .put_file(KEY, b"vt7-secret-value".to_vec(), Mode::new(mode));

        assert_eq!(
            block_on(fixture.store.presence(KEY)),
            SecretStorePresence::Unavailable,
            "a key file at {mode:o} was not treated as untrustworthy",
        );
    }
}

#[test]
fn presence_never_reads_the_key_file_it_reports_on() {
    let fixture = Fixture::new();
    let profile = fixture.profile();
    profile.put_file(KEY, b"vt8-secret-value".to_vec(), Mode::PRIVATE_FILE);
    profile.faults().fail_reads();

    assert_eq!(
        block_on(fixture.store.presence(KEY)),
        SecretStorePresence::Present,
        "a presence check failed the same way a read would, so it read the file",
    );
}
