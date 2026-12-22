use std::time::Duration;

use durable_nats::protocol::{new_corr_id, VERSION};
use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::process::{Child, Command};
use trogon_nats::test_support::{published_port, start_tied};

const ORIGIN: &str = "object-live";

struct Engine {
    child: Child,
    base: String,
    client: reqwest::Client,
}

impl Engine {
    async fn start(url: &str) -> anyhow::Result<Self> {
        let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let mut child = Command::new(env!("CARGO_BIN_EXE_durable-nats"))
            .args([
                "connect-serve",
                "--nats-url",
                url,
                "--http-addr",
                &addr.to_string(),
                "--partitions",
                "1",
            ])
            .kill_on_drop(true)
            .spawn()?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        let base = format!("http://{addr}/durable_nats.v1");
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                anyhow::ensure!(child.try_wait()?.is_none(), "engine exited during startup");
                let info = client
                    .post(format!("{base}.EngineService/Info"))
                    .json(&json!({}))
                    .send()
                    .await;
                if let Ok(reply) = info {
                    let body = reply.error_for_status()?.json::<Value>().await?;
                    anyhow::ensure!(
                        body["capabilities"]
                            .as_array()
                            .is_some_and(|caps| caps.iter().any(|c| c == "object.state.v1")),
                        "missing object capability"
                    );
                    break anyhow::Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await??;
        Ok(Self {
            child,
            base,
            client,
        })
    }

    async fn post(&self, method: &str, body: &Value, status: u16) -> anyhow::Result<Value> {
        let response = self
            .client
            .post(format!("{}.ObjectService/{method}", self.base))
            .json(body)
            .send()
            .await?;
        let actual = response.status();
        let reply: Value = response.json().await?;
        assert_eq!(actual, status, "{method}: {reply}");
        Ok(reply)
    }
}

async fn nats(nc: &async_nats::Client, kind: &str, data: Value) -> anyhow::Result<Value> {
    let inbox = nc.new_inbox();
    let mut sub = nc.subscribe(inbox.clone()).await?;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    let req = json!({
        "kind":kind,
        "head":{"corrId":new_corr_id(),"version":VERSION,"workflow:origin":ORIGIN},
        "data":data,
    });
    nc.publish_with_headers(
        durable_nats::stream::publish_subject(ORIGIN),
        headers,
        serde_json::to_vec(&req)?.into(),
    )
    .await?;
    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing NATS reply"))?;
    let mut reply: Value = serde_json::from_slice(&msg.payload)?;
    assert_eq!(reply["head"]["status"], 200, "{reply}");
    Ok(reply["data"].take())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn object_state_and_receipts_survive_engine_replacement_across_transports(
) -> anyhow::Result<()> {
    let broker = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let url = format!("nats://127.0.0.1:{}", published_port(&broker, 4222).await);
    let nc = {
        let __nats_address = &url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let mut first = Engine::start(&url).await?;
    let lookup = json!({"origin":ORIGIN,"name":"account","key":"alice","commandId":"deposit"});
    let initial = first.post("GetObject", &lookup, 200).await?;
    assert_eq!(initial, json!({"version":"0"}));
    let state = json!({"data":"MTA","headers":{"format":"decimal"}});
    let mut create = json!({
        "origin":ORIGIN,"name":"account","key":"alice","expectedVersion":0,
        "state":state,"commandId":"deposit","fingerprint":"a".repeat(64),"result":{"data":"b2s"}
    });
    for field in ["origin", "expectedVersion", "state", "fingerprint"] {
        let mut invalid = create.clone();
        invalid.as_object_mut().unwrap().remove(field);
        first.post("CommitObject", &invalid, 400).await?;
    }
    let mut invalid = create.clone();
    invalid["expectedVersion"] = json!("9007199254740992");
    first.post("CommitObject", &invalid, 400).await?;
    let mut invalid = lookup.clone();
    invalid["origin"] = json!("invalid\0origin");
    first.post("GetObject", &invalid, 400).await?;
    let committed = first.post("CommitObject", &create, 200).await?;
    assert_eq!(committed["version"], "1");
    assert_eq!(committed["committed"], true);
    assert_eq!(committed["duplicate"], false);
    assert_eq!(committed["receipt"]["result"], create["result"]);
    let acquire =
        json!({"origin":ORIGIN,"name":"account","key":"turn","action":"acquire","leaseMs":30000});
    let token = first.post("TurnObject", &acquire, 200).await?["turnToken"].clone();
    assert!(token.is_string());
    let mut front = acquire.clone();
    front["action"] = json!("enqueue");
    front["waiterId"] = json!("front");
    let mut back = front.clone();
    back["waiterId"] = json!("back");
    assert_eq!(first.post("TurnObject", &front, 200).await?["position"], 1);
    assert_eq!(nats(&nc, "object.turn", back.clone()).await?["position"], 2);
    let claim = json!({"name":"counter","action":"claim","method":"add","leaseMs":1000});
    let submit = json!({"origin":ORIGIN,"name":"counter","key":"k","invocationId":"a",
        "action":"submit","method":"add","input":{"data":"Mw"}});
    assert_eq!(
        first.post("InvokeObject", &submit, 200).await?["sequence"],
        1
    );
    let held = nats(&nc, "object.invoke", claim.clone()).await?;
    let mut checkpoint = json!({"origin":ORIGIN,"name":"counter","key":"k","invocationId":"a",
        "action":"checkpoint","turnToken":held["turnToken"],"state":{"data":"Mw"},
        "progress":{"data":"Mw"},"checkpointIndex":0});
    assert_eq!(
        first.post("InvokeObject", &checkpoint, 200).await?["checkpointIndex"],
        1
    );
    first.child.kill().await?;

    let mut second = Engine::start(&url).await?;
    let mut renew = acquire.clone();
    renew["action"] = json!("renew");
    renew["turnToken"] = token.clone();
    assert_eq!(nats(&nc, "object.turn", renew).await?["turnToken"], token);
    assert_eq!(
        second.post("TurnObject", &acquire, 200).await?,
        json!({"granted":false})
    );
    let mut turn_write = create.clone();
    turn_write["key"] = json!("turn");
    let busy = second.post("CommitObject", &turn_write, 409).await?;
    assert!(busy["message"].as_str().unwrap().contains("turn_busy"));
    let missing_token = second.post("CommitObjectTurn", &turn_write, 409).await?;
    assert!(missing_token["message"]
        .as_str()
        .unwrap()
        .contains("turn_busy"));
    turn_write["turnToken"] = json!("wrong");
    let lost = second.post("CommitObjectTurn", &turn_write, 409).await?;
    assert!(lost["message"].as_str().unwrap().contains("turn_lost"));
    turn_write["turnToken"] = token;
    assert_eq!(
        second.post("CommitObjectTurn", &turn_write, 200).await?["committed"],
        true
    );
    front["action"] = json!("poll");
    back["action"] = json!("poll");
    assert_eq!(second.post("TurnObject", &back, 200).await?["position"], 2);
    assert_eq!(
        nats(&nc, "object.turn", acquire.clone()).await?["granted"],
        false
    );
    let next = nats(&nc, "object.turn", front).await?;
    assert_eq!(next["granted"], true);
    assert_eq!(
        nats(&nc, "object.turn.commit", turn_write).await?["duplicate"],
        true
    );
    assert_eq!(
        second.post("TurnObject", &acquire, 200).await?["granted"],
        false
    );
    let mut release = json!({"origin":ORIGIN,"name":"account","key":"turn","action":"release","turnToken":next["turnToken"]});
    assert_eq!(
        second.post("TurnObject", &release, 200).await?["granted"],
        true
    );
    let last = second.post("TurnObject", &back, 200).await?;
    assert_eq!(last["granted"], true);
    assert_ne!(last["turnToken"], next["turnToken"]);
    release["turnToken"] = last["turnToken"].clone();
    assert_eq!(nats(&nc, "object.turn", release).await?["granted"], true);
    let read = json!({"name":"account","key":"alice","commandId":"deposit"});
    let restored = nats(&nc, "object.get", read.clone()).await?;
    assert_eq!(restored["version"], 1);
    assert_eq!(restored["state"], state);
    assert_eq!(restored["receipt"]["result"], create["result"]);

    let contender = json!({"origin":ORIGIN,"name":"account","key":"alice",
        "expectedVersion":"1","state":{"data":"MTE"}});
    let other = json!({"name":"account","key":"alice","expectedVersion":1,"state":{"data":"MTI"}});
    let (http, wire) = tokio::try_join!(
        second.post("CommitObject", &contender, 200),
        nats(&nc, "object.commit", other.clone())
    )?;
    assert_eq!(http["version"], "2");
    assert_eq!(wire["version"], 2);
    assert_ne!(
        http["committed"].as_bool().unwrap(),
        wire["committed"].as_bool().unwrap()
    );
    let winner = if http["committed"] == true {
        &contender
    } else {
        &other
    };
    let stale = second.post("CommitObject", &contender, 200).await?;
    assert_eq!(
        stale,
        json!({"version":"2","committed":false,"duplicate":false})
    );
    let duplicate = second.post("CommitObject", &create, 200).await?;
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["version"], "1");
    assert_eq!(duplicate["receipt"], committed["receipt"]);
    create["fingerprint"] = json!("b".repeat(64));
    let conflict = second.post("CommitObject", &create, 409).await?;
    assert_eq!(conflict["code"], "already_exists");
    assert!(conflict["message"]
        .as_str()
        .unwrap()
        .contains("command_conflict"));
    let current = second.post("GetObject", &lookup, 200).await?;
    assert_eq!(current["state"], winner["state"]);
    assert_eq!(current["version"], "2");
    assert_eq!(current["receipt"], committed["receipt"]);
    assert_eq!(
        nats(&nc, "object.get", read).await?["state"],
        winner["state"]
    );
    // An abandoned grant can expire without any state transition or explicit release.
    let mut short = acquire.clone();
    short["leaseMs"] = json!(1000);
    let abandoned = nats(&nc, "object.turn", short).await?;
    assert_eq!(abandoned["granted"], true);
    tokio::time::sleep(Duration::from_millis(1250)).await;
    let successor = second.post("TurnObject", &acquire, 200).await?;
    assert_eq!(successor["granted"], true);
    assert_ne!(abandoned["turnToken"], successor["turnToken"]);
    let mut fresh = json!({"origin":ORIGIN, "name":"account","key":"turn",
        "expectedVersion":1, "state":{"data":"MTE"}, "turnToken":abandoned["turnToken"]});
    let fenced = second.post("CommitObjectTurn", &fresh, 409).await?;
    assert!(fenced["message"].as_str().unwrap().contains("turn_lost"));
    fresh["turnToken"] = successor["turnToken"].clone();
    assert_eq!(nats(&nc, "object.turn.commit", fresh).await?["version"], 2);
    let stored = second.post("InvokeObject", &submit, 200).await?;
    assert_eq!(stored["status"], "queued");
    assert_eq!(stored["checkpointIndex"], 1);
    assert!(stored.get("turnToken").is_none());
    let mut competing = Engine::start(&url).await?;
    let mut acquire = claim;
    acquire["origin"] = json!(ORIGIN);
    acquire["leaseMs"] = json!(30000);
    let (left, right) = tokio::try_join!(
        second.post("InvokeObject", &acquire, 200),
        competing.post("InvokeObject", &acquire, 200),
    )?;
    let (retry, idle) = if left["status"] == "idle" {
        (right, left)
    } else {
        (left, right)
    };
    assert_eq!(idle, json!({"status":"idle"}));
    assert_eq!(retry["attempt"], 2);
    assert_eq!(retry["state"], checkpoint["state"]);
    assert_eq!(retry["progress"], checkpoint["progress"]);
    assert_ne!(retry["turnToken"], held["turnToken"]);
    checkpoint["checkpointIndex"] = json!(1);
    let fenced = second.post("InvokeObject", &checkpoint, 409).await?;
    assert!(fenced["message"].as_str().unwrap().contains("turn_lost"));
    let done = json!({"name":"counter","key":"k","invocationId":"a","action":"complete",
       "checkpointIndex":1,"turnToken":retry["turnToken"],"state":{"data":"NA"},"result":{"data":"NA"}});
    let committed = nats(&nc, "object.invoke", done).await?;
    assert_eq!(committed["status"], "succeeded");
    assert_eq!(
        competing.post("InvokeObject", &submit, 200).await?,
        committed
    );
    competing.child.kill().await?;
    concurrent_registrations(&url, &second).await?;
    second.child.kill().await?;
    Ok(())
}

async fn concurrent_registrations(url: &str, first: &Engine) -> anyhow::Result<()> {
    let mut second = Engine::start(url).await?;
    let mut request = json!({"origin":ORIGIN,"name":"account","key":"race",
        "action":"acquire","leaseMs":30000});
    let owner = first.post("TurnObject", &request, 200).await?;
    request["action"] = json!("enqueue");
    request["waiterId"] = json!("left");
    let mut other = request.clone();
    other["waiterId"] = json!("right");
    let (left, right) = tokio::try_join!(
        first.post("TurnObject", &request, 200),
        second.post("TurnObject", &other, 200),
    )?;
    let (mut head, mut tail) = match (left["position"].as_u64(), right["position"].as_u64()) {
        (Some(1), Some(2)) => (request, other),
        (Some(2), Some(1)) => (other, request),
        _ => anyhow::bail!("expected two distinct positions, got {left} and {right}"),
    };
    let mut release = json!({"origin":ORIGIN,"name":"account","key":"race",
        "action":"release","turnToken":owner["turnToken"]});
    assert_eq!(
        second.post("TurnObject", &release, 200).await?["granted"],
        true
    );
    head["action"] = json!("poll");
    tail["action"] = json!("poll");
    assert_eq!(first.post("TurnObject", &tail, 200).await?["position"], 2);
    let grant = second.post("TurnObject", &head, 200).await?;
    assert_eq!(grant["granted"], true);
    assert_eq!(first.post("TurnObject", &head, 200).await?, grant);
    release["turnToken"] = grant["turnToken"].clone();
    assert_eq!(
        first.post("TurnObject", &release, 200).await?["granted"],
        true
    );
    assert_eq!(
        second.post("TurnObject", &tail, 200).await?["granted"],
        true
    );
    second.child.kill().await?;
    Ok(())
}
