use std::sync::Mutex;
use std::time::SystemTime;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::{Credential, Profile, UnixMillis};

use super::*;
use crate::session_store::SessionStore;

#[derive(Default)]
struct FakeTime {
    elapsed: Mutex<std::time::Duration>,
}

impl Clock for FakeTime {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + self.elapsed()
    }

    fn elapsed(&self) -> std::time::Duration {
        *self.elapsed.lock().expect("no test panics holding this")
    }
}

#[async_trait]
impl Timer for FakeTime {
    async fn sleep(&self, duration: std::time::Duration) {
        *self.elapsed.lock().expect("no test panics holding this") += duration;
    }
}

fn subscription_store(home: &Arc<MemoryPrivateDir>) -> SubscriptionSessionStore {
    subscription_store_for(home, Profile::CHATGPT_AUTH_FILE, "chatgpt-auth.lock", "ChatGPT")
}

fn subscription_store_for(
    home: &Arc<MemoryPrivateDir>,
    auth_file: &'static str,
    lock_file: &'static str,
    label: &'static str,
) -> SubscriptionSessionStore {
    let time = Arc::new(FakeTime::default());
    SubscriptionSessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        auth_file,
        lock_file,
        label,
        Arc::clone(&time) as Arc<dyn Clock>,
        time as Arc<dyn Timer>,
    )
}

fn session() -> SubscriptionSession {
    SubscriptionSession {
        access_token: Credential::new("access").expect("a token"),
        refresh_token: Credential::new("refresh").expect("a token"),
        expires_at: UnixMillis::new(1),
        account_id: "rust-acct-123".to_owned(),
    }
}

#[test]
fn a_subscription_session_saved_under_the_lock_is_read_back() {
    let home = MemoryPrivateDir::new();
    let store = subscription_store(&home);
    block_on(async {
        store
            .begin(&CancelToken::new())
            .await
            .expect("a writable home")
            .save(&session())
            .await
            .expect("a writable file");
    });
    assert_eq!(block_on(store.read()), Some(session()));
}

fn assert_invalid_account_preserves_session(auth_file: &'static str, lock_file: &'static str, label: &'static str) {
    let home = MemoryPrivateDir::new();
    let store = subscription_store_for(&home, auth_file, lock_file, label);
    block_on(async {
        let mutation = store.begin(&CancelToken::new()).await.expect("writable");
        mutation.save(&session()).await.expect("valid session");
        let profile = home.dir(Profile::DIR_NAME).expect("profile created");
        let original = profile.read(auth_file).expect("session saved");
        let entries = profile.names();
        for account_id in [
            "acct\r\ninjected".to_owned(),
            "".to_owned(),
            "acct\tother".to_owned(),
            "a".repeat(1025),
        ] {
            let mut invalid = session();
            invalid.account_id = account_id;
            assert!(
                matches!(mutation.save(&invalid).await, Err(StoreError::InvalidAccountId(_))),
                "invalid account accepted by {label}"
            );
            assert_eq!(profile.read(auth_file), Some(original.clone()));
            assert_eq!(profile.names(), entries);
            assert_eq!(mutation.load().await.expect("readable"), Some(session()));
        }
    });
    assert_eq!(block_on(store.read()), Some(session()));
}

#[test]
fn invalid_chatgpt_account_ids_cannot_replace_a_saved_session() {
    assert_invalid_account_preserves_session(Profile::CHATGPT_AUTH_FILE, "chatgpt-auth.lock", "ChatGPT");
}

#[test]
fn invalid_grok_account_ids_cannot_replace_a_saved_session() {
    assert_invalid_account_preserves_session(Profile::GROK_AUTH_FILE, "grok-auth.lock", "Grok");
}

#[test]
fn sibling_store_shares_the_same_home_as_trogonai_login() {
    let home = MemoryPrivateDir::new();
    let time = Arc::new(FakeTime::default());
    let trogonai = SessionStore::new(
        PrivateStore::new(Arc::clone(&home) as Arc<dyn PrivateDirHandle>),
        Arc::clone(&time) as Arc<dyn Clock>,
        time.clone() as Arc<dyn Timer>,
    );
    let chatgpt = trogonai.subscription_store(Profile::CHATGPT_AUTH_FILE, "chatgpt-auth.lock", "ChatGPT");
    block_on(async {
        chatgpt
            .begin(&CancelToken::new())
            .await
            .expect("writable")
            .save(&session())
            .await
            .expect("saved");
    });
    assert_eq!(block_on(chatgpt.read()), Some(session()));
}
#[test]
fn subscription_sibling_keeps_selected_leaf_and_cannot_read_default_credentials() {
    let home = MemoryPrivateDir::new();
    let time = Arc::new(FakeTime::default());
    let parent = PrivateStore::new(Arc::clone(&home) as Arc<dyn PrivateDirHandle>);
    let selected = parent.clone().with_profile(&Profile::at("/profiles/chosen")).unwrap();
    let trogonai = SessionStore::new(selected, time.clone(), time.clone());
    let chosen = trogonai.subscription_store(Profile::CHATGPT_AUTH_FILE, "chatgpt-auth.lock", "ChatGPT");
    block_on(async {
        chosen
            .begin(&CancelToken::new())
            .await
            .unwrap()
            .save(&session())
            .await
            .unwrap();
    });
    let default = SessionStore::new(parent, time.clone(), time).subscription_store(
        Profile::CHATGPT_AUTH_FILE,
        "chatgpt-auth.lock",
        "ChatGPT",
    );
    assert_eq!(block_on(chosen.read()), Some(session()));
    assert_eq!(block_on(default.read()), None);
    assert!(home.dir("chosen").is_some());
    assert!(home.dir(Profile::DIR_NAME).is_none());
}
