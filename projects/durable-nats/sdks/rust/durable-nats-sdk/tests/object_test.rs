use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use durable_nats_sdk::network::{LocalNetwork, Network};
use durable_nats_sdk::{
    Client, ClientConfig, ClientError, ObjectDefinition, Result, OBJECT_STATE_CAPABILITY,
};
use futures::Stream;
use serde_json::{json, Value};

fn config(group: &str) -> ClientConfig {
    ClientConfig::new("local://", "http://local").group(group)
}

#[tokio::test]
async fn views_never_create_objects_and_state_is_scoped_to_origin_name_and_key() -> Result<()> {
    let network = Arc::new(LocalNetwork::new());
    let client = Client::try_with_network(config("alpha"), network.clone())?;
    let other = Client::try_with_network(config("beta"), network.clone())?;
    assert!(client
        .engine_info()
        .await?
        .supports(OBJECT_STATE_CAPABILITY));
    let zero = ObjectDefinition::new("counter", 0_i64)?;
    let alice = client.object(&zero, "alice")?;
    assert_eq!(alice.key(), "alice");
    assert_eq!(alice.view(|ctx| *ctx.state).await?, 0);
    let different = ObjectDefinition::new("counter", 7_i64)?;
    let from_seven = client.object(&different, "alice")?;
    assert_eq!(from_seven.view(|ctx| *ctx.state).await?, 7);
    assert_eq!(
        alice
            .call("add", 10, None, |ctx, n: i64| {
                assert_eq!(ctx.key, "alice");
                *ctx.state += n;
                Ok(*ctx.state)
            })
            .await?,
        10
    );
    assert_eq!(from_seven.view(|ctx| *ctx.state).await?, 10);
    let independent = ObjectDefinition::new("other", 0_i64)?;
    for handle in [
        client.object(&independent, "alice")?,
        client.object(&zero, "bob")?,
        other.object(&zero, "alice")?,
    ] {
        assert_eq!(handle.view(|ctx| *ctx.state).await?, 0);
    }
    let err = alice
        .call_no_input("rollback", None, |ctx| -> Result<()> {
            *ctx.state = 14;
            Err(ClientError::Rejected("stopped".into()))
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Rejected(_)));
    assert_eq!(alice.view(|ctx| *ctx.state).await?, 10);
    Ok(())
}

#[tokio::test]
async fn receipt_replay_handles_absent_input_null_and_conflicts() -> Result<()> {
    let client = Client::local();
    let obj = client.object(&ObjectDefinition::new("counter", 0_i64)?, "test")?;
    let calls = AtomicUsize::new(0);
    let increment = |ctx: durable_nats_sdk::ObjectContext<'_, i64>| {
        calls.fetch_add(1, Ordering::Relaxed);
        *ctx.state += 1;
        Ok(*ctx.state)
    };
    assert_eq!(obj.call_no_input("inc", Some("once"), increment).await?, 1);
    assert_eq!(obj.call_no_input("inc", Some("twice"), increment).await?, 2);
    assert_eq!(obj.call_no_input("inc", Some("once"), increment).await?, 1);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert!(matches!(
        obj.call("inc", (), Some("once"), |_, _| Ok(())).await,
        Err(ClientError::ObjectCommandConflict)
    ));
    assert!(matches!(
        obj.call_no_input("dec", Some("once"), increment).await,
        Err(ClientError::ObjectCommandConflict)
    ));
    assert_eq!(obj.view(|ctx| *ctx.state).await?, 2);
    Ok(())
}

#[tokio::test]
async fn invalid_inputs_and_unreadable_state_or_results_do_not_commit() -> Result<()> {
    let client = Client::local();
    let def = ObjectDefinition::new("n", 0.0_f64)?;
    let obj = client.object(&def, "k")?;
    for id in ["", "a\0b"] {
        assert!(ObjectDefinition::new(id, 0).is_err());
        assert!(client.object(&def, id).is_err());
        assert!(obj
            .call_no_input("inc", Some(id), |_| Ok(()))
            .await
            .is_err());
        assert!(obj.call_no_input(id, None, |_| Ok(())).await.is_err());
    }
    assert!(obj
        .call_no_input("fail", None, |ctx| {
            *ctx.state = f64::INFINITY;
            Ok(())
        })
        .await
        .is_err());
    assert!(obj
        .call_no_input("fail", Some("cmd"), |ctx| {
            *ctx.state = 4.0;
            Ok(f64::NAN)
        })
        .await
        .is_err());
    assert!(obj
        .call("fail", 1u64 << 53, Some("cmd"), |_, _| Ok(()))
        .await
        .is_err());
    assert_eq!(obj.view(|ctx| *ctx.state).await?, 0.0);
    Ok(())
}

#[cfg(feature = "payload-protection")]
#[test]
fn protected_client_cannot_bind_an_unprotected_object() {
    use durable_nats_sdk::{KeyAlias, KeyEntry, OriginProtection, PayloadProtection};
    let name = KeyAlias::parse("test").unwrap();
    let entry = KeyEntry::new([1; 32], [2; 32], false).unwrap();
    let protection = OriginProtection::new(name.clone(), [(name, entry)].into()).unwrap();
    let client = Client::local_with_protection(PayloadProtection::single("local", protection));
    assert!(matches!(
        client.actor("n", "k"),
        Err(ClientError::InvalidRequest { .. })
    ));
    assert!(matches!(
        client.actor_worker(&ObjectDefinition::new("n", 0).unwrap()),
        Err(ClientError::InvalidRequest { .. })
    ));
    assert!(matches!(
        client.object(&ObjectDefinition::new("n", 0).unwrap(), "k"),
        Err(ClientError::InvalidRequest { .. })
    ));
}

enum Fault {
    Stale,
    StaleOnce,
    Lost,
    Malformed,
    BadHash,
    UnsafeState,
    UnsafeResult,
    Duplicate,
}

struct FaultNetwork {
    fault: Fault,
    commits: AtomicUsize,
}

#[async_trait]
impl Network for FaultNetwork {
    async fn send(&self, body: String) -> Result<String> {
        let request: Value = serde_json::from_str(&body)?;
        let data = match request["kind"].as_str().unwrap() {
            "object.get" => {
                let current = self.commits.load(Ordering::Relaxed);
                if matches!(self.fault, Fault::UnsafeState) {
                    json!({"version":1,"state":{"data":"OTAwNzE5OTI1NDc0MDk5Mg"}})
                } else if matches!(self.fault, Fault::BadHash) {
                    json!({"version":1,"state":{"data":"MQ"},"receipt":{"version":1,"fingerprint":"short"}})
                } else if current == 0 {
                    json!({"version":0})
                } else {
                    json!({"version":current,"state":{"data":"MTA"}})
                }
            }
            "object.commit" => {
                let previous = self.commits.fetch_add(1, Ordering::Relaxed);
                assert_eq!(request["data"]["expectedVersion"], previous);
                match self.fault {
                    Fault::Lost => return Err(ClientError::ConnectionError("lost reply".into())),
                    Fault::Malformed => json!({"version":1,"duplicate":false}),
                    Fault::UnsafeResult | Fault::Duplicate => {
                        let data = if matches!(self.fault, Fault::UnsafeResult) {
                            "OTAwNzE5OTI1NDc0MDk5Mg"
                        } else {
                            "MTA"
                        };
                        json!({"version":2,"duplicate":true,"committed":true,
                            "receipt":{"version":2,"fingerprint":request["data"]["fingerprint"],"result":{"data":data}}})
                    }
                    Fault::StaleOnce if previous > 0 => {
                        assert_eq!(request["data"]["state"]["data"], "MTE");
                        json!({"version":previous+1,"committed":true,"duplicate":false})
                    }
                    _ => json!({"version":previous+1,"committed":false,"duplicate":false}),
                }
            }
            _ => panic!("unexpected request"),
        };
        Ok(json!({"kind":request["kind"],"head":{"corrId":request["head"]["corrId"],"status":200,"version":request["head"]["version"]},"data":data}).to_string())
    }
    async fn subscribe(&self, _: &str) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        unreachable!()
    }
    fn new_inbox(&self) -> String {
        unreachable!()
    }
}

#[tokio::test]
async fn only_explicit_staleness_retries_and_each_attempt_reloads_state() -> Result<()> {
    for fault in [
        Fault::Stale,
        Fault::StaleOnce,
        Fault::Lost,
        Fault::Malformed,
        Fault::BadHash,
        Fault::UnsafeState,
        Fault::UnsafeResult,
        Fault::Duplicate,
    ] {
        let network = Arc::new(FaultNetwork {
            fault,
            commits: AtomicUsize::default(),
        });
        let client = Client::try_with_network(config("test"), network.clone())?;
        let obj = client.object(&ObjectDefinition::new("counter", 0_i64)?, "a")?;
        let id = matches!(
            network.fault,
            Fault::BadHash | Fault::UnsafeResult | Fault::Duplicate
        )
        .then_some("cmd");
        let result = obj
            .call_no_input("increment", id, |ctx| {
                *ctx.state += 1;
                Ok(*ctx.state)
            })
            .await;
        let expected = match network.fault {
            Fault::Stale => {
                assert!(matches!(result, Err(ClientError::ObjectContention)));
                8
            }
            Fault::StaleOnce => {
                assert_eq!(result?, 11);
                2
            }
            Fault::Lost => {
                assert!(matches!(result, Err(ClientError::ConnectionError(_))));
                1
            }
            Fault::Malformed => {
                assert!(matches!(result, Err(ClientError::MalformedReply(_))));
                1
            }
            Fault::Duplicate => {
                assert_eq!(result?, 10);
                1
            }
            Fault::UnsafeResult => {
                assert!(matches!(result, Err(ClientError::MalformedReply(_))));
                1
            }
            Fault::BadHash | Fault::UnsafeState => {
                assert!(matches!(result, Err(ClientError::MalformedReply(_))));
                0
            }
        };
        assert_eq!(network.commits.load(Ordering::Relaxed), expected);
    }
    Ok(())
}
