use std::collections::{BTreeMap, HashMap, HashSet};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use durable_nats_sdk::codec;
use durable_nats_sdk::durable::{ArgsDigest, ChildIdentity, ARGS_TAG};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::{Network, NetworkConnectionState, Transport};
use durable_nats_sdk::recorded::{UnitInterval, FLUSH_FUNCTION};
use durable_nats_sdk::wire::{
    DurablePromise, RequestHead, ResponseEnvelope, ResponseHead, Value, VERSION,
};
use futures::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};

use crate::{Batch, BatchEntry, Runtime, JOURNAL_HEADER, MODULE_TAG, RUNTIME_TAG};

mod protected;

pub(crate) const WAIT_HEADER: &str = "workflow:wasm-wait";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Wait {
    pub kind: String,
    pub target: String,
    pub sequence: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CaptureError {
    #[error("unsupported capture version")]
    UnsupportedVersion,
    #[error("capture contains protected data")]
    Protected,
    #[error("insufficient replay history")]
    InsufficientHistory,
    #[error("corrupt replay capture")]
    Corrupt,
}

/// A validated snapshot. Never include retained payloads in diagnostics.
pub struct Capture {
    pub(crate) version: u32,
    pub(crate) origin: String,
    pub(crate) revision: u64,
    pub(crate) root: DurablePromise,
    pub(crate) runtime: Option<Runtime>,
    pub(crate) children: Vec<DurablePromise>,
    pub(crate) references: Vec<DurablePromise>,
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capture")
            .field("version", &self.version)
            .field("revision", &self.revision)
            .field("children", &self.children.len())
            .field("references", &self.references.len())
            .finish_non_exhaustive()
    }
}

impl Capture {
    pub fn parse(bytes: &[u8]) -> Result<Self, CaptureError> {
        let snapshot = Self::from_wire(bytes)?;
        snapshot.validate()?;
        Ok(snapshot)
    }

    fn from_wire(bytes: &[u8]) -> Result<Self, CaptureError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            version: u32,
            origin: String,
            revision: u64,
            root: DurablePromise,
            children: Vec<DurablePromise>,
            references: Vec<DurablePromise>,
        }

        let wire: Wire = serde_json::from_slice(bytes).map_err(|_| CaptureError::Corrupt)?;
        Ok(Self {
            version: wire.version,
            origin: wire.origin,
            revision: wire.revision,
            runtime: wire
                .root
                .tags
                .get(RUNTIME_TAG)
                .map(|tag| Runtime::parse(tag))
                .transpose()?,
            root: wire.root,
            children: wire.children,
            references: wire.references,
        })
    }

    pub(crate) fn tail(&self) -> Result<Batch, CaptureError> {
        batch(&self.root.value)
    }

    fn records(&self) -> impl Iterator<Item = &DurablePromise> {
        std::iter::once(&self.root)
            .chain(&self.children)
            .chain(&self.references)
    }

    fn validate(&self) -> Result<(), CaptureError> {
        use CaptureError::*;
        if self.version != 1 {
            return Err(UnsupportedVersion);
        }
        if self.origin.is_empty() || self.revision == 0 {
            return Err(Corrupt);
        }

        let mut ids = HashMap::new();
        let mut settlements = HashSet::new();
        for p in self.records() {
            if ids.insert(p.id.as_str(), p).is_some()
                || p.id.is_empty()
                || p.tags
                    .get("workflow:origin")
                    .is_some_and(|o| o != &self.origin)
                || p.settlement_seq
                    .is_some_and(|n| n == 0 || !settlements.insert(n))
            {
                return Err(Corrupt);
            }
            clear(&p.param)?;
            clear(&p.value)?;
            if p.tags.get(ARGS_TAG).is_some_and(|d| d.starts_with("v1.")) {
                return Err(Protected);
            }
            if !valid_state(p) {
                return Err(Corrupt);
            }
            if p.is_resolved() {
                codec::decode::<Json>(&p.value).map_err(|_| Corrupt)?;
            }
        }

        self.validate_root()?;
        let targets = self.validate_journal(&ids)?;
        self.validate_references(&targets)
    }

    fn validate_root(&self) -> Result<(), CaptureError> {
        use CaptureError::*;
        let pin = self.root.tags.get(MODULE_TAG).ok_or(InsufficientHistory)?;
        if !pin.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }) || self
            .root
            .tags
            .get("workflow:fn")
            .is_none_or(String::is_empty)
        {
            return Err(Corrupt);
        }
        let input = codec::decode::<Json>(&self.root.param)
            .map_err(|_| Corrupt)?
            .ok_or(Corrupt)?;
        if input.as_i64().is_none()
            && !input
                .as_array()
                .is_some_and(|a| a.len() == 1 && a[0].as_i64().is_some())
        {
            return Err(Corrupt);
        }
        if self.root.is_resolved() {
            codec::decode::<i64>(&self.root.value)
                .map_err(|_| Corrupt)?
                .ok_or(Corrupt)?;
        }
        self.tail()?;
        Ok(())
    }

    fn validate_journal(
        &self,
        ids: &HashMap<&str, &DurablePromise>,
    ) -> Result<HashSet<String>, CaptureError> {
        use CaptureError::*;
        let mut targets = HashSet::new();
        for (index, child) in self.children.iter().enumerate() {
            if child.id != format!("{}/{index}", self.root.id)
                || child.tags.get("workflow:branch") != Some(&self.root.id)
                || ["workflow:parent", "workflow:run"]
                    .iter()
                    .any(|key| child.tags.get(*key).is_some_and(|id| id != &self.root.id))
            {
                return Err(Corrupt);
            }
            if let Some(wait) = validate_child(child)? {
                if wait.sequence as usize != index
                    || wait.target.is_empty()
                    || !matches!(wait.kind.as_str(), "external" | "await_child")
                {
                    return Err(Corrupt);
                }
                let target = ids.get(wait.target.as_str()).ok_or(InsufficientHistory)?;
                if wait.target == self.root.id
                    || (wait.kind == "external" && !is_external(target))
                    || (target.is_pending()
                        && (self.root.is_resolved() || index + 1 != self.children.len()))
                {
                    return Err(Corrupt);
                }
                targets.insert(wait.target);
            }
        }

        Ok(targets)
    }

    fn validate_references(&self, targets: &HashSet<String>) -> Result<(), CaptureError> {
        use CaptureError::Corrupt;
        let prefix = format!("{}/", self.root.id);
        for p in &self.references {
            // The SDK walks numeric child IDs until 404. References must never
            // extend that walk or supply a missing child.
            let suffix = p.id.strip_prefix(&prefix);
            if suffix.is_some_and(|s| s.parse::<u32>().is_ok()) {
                return Err(Corrupt);
            }
            if let Some(change) = suffix.and_then(|s| s.strip_prefix("version/")) {
                if change.is_empty()
                    || p.tags.get("workflow:version").map(String::as_str) != Some(change)
                {
                    return Err(Corrupt);
                }
                let v = codec::decode::<u32>(&p.param)
                    .map_err(|_| Corrupt)?
                    .ok_or(Corrupt)?;
                if !p.is_pending()
                    && (!p.is_resolved()
                        || codec::decode::<u32>(&p.value).map_err(|_| Corrupt)? != Some(v))
                {
                    return Err(Corrupt);
                }
            } else if p.tags.contains_key("workflow:version") || !targets.contains(&p.id) {
                return Err(Corrupt);
            }
        }
        Ok(())
    }

    pub(crate) fn transport(&self) -> (Arc<Transport>, Arc<CaptureNetwork>) {
        let network = Arc::new(CaptureNetwork {
            origin: self.origin.clone(),
            records: self.records().map(|p| (p.id.clone(), p.clone())).collect(),
            ..Default::default()
        });
        (
            Arc::new(Transport::new(network.clone(), &self.origin)),
            network,
        )
    }
}

fn valid_state(p: &DurablePromise) -> bool {
    match p.state.as_str() {
        "pending" => {
            p.settled_at.is_none()
                && p.settlement_seq.is_none()
                && p.value.data.as_deref().is_none_or(str::is_empty)
                && p.value.headers.as_ref().is_none_or(HashMap::is_empty)
        }
        "resolved" | "rejected" | "rejected_timedout" | "rejected_canceled" => {
            p.settled_at.is_some()
        }
        _ => false,
    }
}

fn is_external(p: &DurablePromise) -> bool {
    let tag = |name: &str| p.tags.get(name).map(String::as_str);
    tag("workflow:external") == Some("true")
        || tag("workflow:timer") == Some("true")
        || tag("workflow:scope") == Some("global")
        || tag("workflow:target").is_some_and(|t| !t.is_empty())
}

fn header<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.headers.as_ref()?.get(name).map(String::as_str)
}

fn clear(value: &Value) -> Result<(), CaptureError> {
    if header(value, "durable-nats:key-alias").is_some() {
        return Err(CaptureError::Protected);
    }
    // Also reject a protected envelope stripped of its key header.
    if value
        .data
        .as_deref()
        .and_then(|data| URL_SAFE_NO_PAD.decode(data).ok())
        .and_then(|bytes| serde_json::from_slice::<Json>(&bytes).ok())
        .is_some_and(|value| value["alg"] == "A256GCM")
    {
        return Err(CaptureError::Protected);
    }
    Ok(())
}

fn batch(value: &Value) -> Result<Batch, CaptureError> {
    let Some(raw) = header(value, JOURNAL_HEADER) else {
        return Ok(Batch::default());
    };
    let batch: Batch = serde_json::from_str(raw).map_err(|_| CaptureError::Corrupt)?;
    if batch.entries().iter().any(
        |entry| matches!(entry, BatchEntry::Random(v) if UnitInterval::new(v.as_f64()).is_none()),
    ) {
        return Err(CaptureError::Corrupt);
    }
    Ok(batch)
}

fn validate_child(p: &DurablePromise) -> Result<Option<Wait>, CaptureError> {
    use CaptureError::*;
    let recorded = batch(&p.param)?;
    let marker = header(&p.param, WAIT_HEADER);
    match ChildIdentity::of(p) {
        ChildIdentity::Function(name) if name == FLUSH_FUNCTION => {
            if let Some(marker) = marker {
                return serde_json::from_str(marker).map(Some).map_err(|_| Corrupt);
            }
            if recorded.is_empty() {
                return Err(Corrupt);
            }
        }
        ChildIdentity::Timer if marker.is_none() => (),
        ChildIdentity::Function(name) if marker.is_none() && !name.is_empty() => {
            let digest = ArgsDigest::stored(p).ok_or(InsufficientHistory)?;
            let args = codec::decode::<Vec<Value>>(&p.param)
                .map_err(|_| Corrupt)?
                .unwrap_or_default();
            for arg in &args {
                clear(arg)?;
                codec::decode::<Json>(arg).map_err(|_| Corrupt)?;
            }
            if ArgsDigest::of(&args).map_err(|_| Corrupt)? != digest {
                return Err(Corrupt);
            }
        }
        _ => return Err(Corrupt),
    }
    Ok(None)
}

#[derive(Default)]
pub(crate) struct CaptureNetwork {
    origin: String,
    records: BTreeMap<String, DurablePromise>,
    reads: AtomicUsize,
    denied_writes: AtomicUsize,
    denied_subscriptions: AtomicUsize,
}

impl CaptureNetwork {
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }

    pub fn denied_writes(&self) -> usize {
        self.denied_writes.load(Ordering::Relaxed)
    }

    pub fn denied_subscriptions(&self) -> usize {
        self.denied_subscriptions.load(Ordering::Relaxed)
    }

    fn search(&self, data: Json) -> Result<Json, ClientError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Filter {
            state: Option<String>,
            #[serde(default)]
            tags: HashMap<String, String>,
            cursor: Option<String>,
            limit: Option<u32>,
        }
        let filter: Filter = serde_json::from_value(data).map_err(|_| invalid_read())?;
        let limit = filter.limit.unwrap_or(100).clamp(1, 1000) as usize;
        let mut matching = self.records.values().filter(|p| {
            filter.cursor.as_ref().is_none_or(|id| p.id > *id)
                && filter.state.as_ref().is_none_or(|s| p.state == *s)
                && filter
                    .tags
                    .iter()
                    .all(|(key, value)| p.tags.get(key) == Some(value))
        });
        let page: Vec<_> = matching.by_ref().take(limit).collect();
        let cursor = if matching.next().is_some() {
            page.last().map(|p| &p.id)
        } else {
            None
        };
        Ok(json!({"promises": page, "cursor": cursor}))
    }
}

fn invalid_read() -> ClientError {
    ClientError::Terminal("invalid offline read".into())
}

#[async_trait::async_trait]
impl Network for CaptureNetwork {
    async fn send(&self, request_json: String) -> Result<String, ClientError> {
        #[derive(Deserialize)]
        struct Request {
            head: RequestHead,
            kind: String,
            data: Json,
        }
        let request: Request = serde_json::from_str(&request_json).map_err(|_| invalid_read())?;
        if request.head.origin != self.origin || request.head.version != VERSION {
            return Err(invalid_read());
        }
        let (status, data) = match request.kind.as_str() {
            "promise.get" => {
                let id = request.data["id"].as_str().ok_or_else(invalid_read)?;
                match self.records.get(id) {
                    Some(p) => (200, json!({"promise": p})),
                    None => (404, json!({"message": "outside capture"})),
                }
            }
            "promise.search" => (200, self.search(request.data)?),
            _ => {
                self.denied_writes.fetch_add(1, Ordering::Relaxed);
                return Err(ClientError::ReplayReadOnly {
                    operation: request.kind,
                });
            }
        };
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(serde_json::to_string(&ResponseEnvelope {
            head: ResponseHead {
                status,
                corr_id: request.head.corr_id,
                version: VERSION.into(),
            },
            kind: request.kind,
            data,
        })?)
    }

    async fn subscribe(
        &self,
        _: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>, ClientError> {
        self.denied_subscriptions.fetch_add(1, Ordering::Relaxed);
        Err(ClientError::ReplayReadOnly {
            operation: "subscribe".into(),
        })
    }

    fn new_inbox(&self) -> String {
        String::new()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        NetworkConnectionState::Disconnected
    }

    fn routing_origin(&self) -> Option<&str> {
        Some(&self.origin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use durable_nats_sdk::promises::{PromiseClient, SearchOptions};

    fn snapshot() -> Json {
        let wait = json!({"kind": "external", "sequence": 0, "target": "approval"});
        json!({
            "version": 1, "revision": 9, "origin": "test",
            "root": {
                "id": "a/run", "state": "pending", "createdAt": 1, "timeoutAt": 90,
                "tags": {"workflow:fn": "wf", MODULE_TAG: crate::ModuleHash::of(b"guest").as_str()},
                "param": codec::encode(&[1]).unwrap(), "value": {}
            },
            "children": [{
                "id": "a/run/0", "state": "resolved", "createdAt": 2, "timeoutAt": 90,
                "settledAt": 3, "settlementSeq": 1,
                "tags": {"workflow:fn": FLUSH_FUNCTION, "workflow:branch": "a/run"},
                "param": {"headers": {WAIT_HEADER: wait.to_string()}}, "value": {}
            }],
            "references": [{
                "id": "approval", "state": "pending", "createdAt": 4, "timeoutAt": 90,
                "tags": {"workflow:external": "true"}, "param": {}, "value": {}
            }]
        })
    }

    fn parse(json: &Json) -> Result<Capture, CaptureError> {
        Capture::parse(&serde_json::to_vec(json).unwrap())
    }

    #[test]
    fn rejects_invalid_revisions_gaps_and_references_that_extend_the_sdk_journal() {
        use CaptureError::*;
        let mut data = snapshot();
        assert_eq!(parse(&data).unwrap().children.len(), 1);
        for (path, value, error) in [
            ("/version", json!(2), UnsupportedVersion),
            ("/revision", json!(0), Corrupt),
            ("/root/state", json!("resolved"), Corrupt),
            ("/children/0/id", json!("a/run/1"), Corrupt),
            ("/children/0/value", json!({"data":"??"}), Corrupt),
            ("/children/0/tags/workflow:branch", json!("other"), Corrupt),
            ("/references", json!([]), InsufficientHistory),
            ("/references/0/tags", json!({}), Corrupt),
            ("/references/0/id", json!("a/run/0"), Corrupt),
        ] {
            let mut input = data.clone();
            *input.pointer_mut(path).unwrap() = value;
            assert_eq!(parse(&input).unwrap_err(), error, "{path}");
        }

        data["references"][0]["id"] = json!("a/run/1");
        data["children"][0]["param"]["headers"][WAIT_HEADER] =
            json!(json!({"kind":"external","sequence":0,"target":"a/run/1"}).to_string());
        assert_eq!(parse(&data).unwrap_err(), Corrupt);
    }

    #[test]
    fn only_accepts_version_markers_under_the_matching_run_and_change_id() {
        let mut data = snapshot();
        let marker = json!({
            "id": "a/run/version/v", "state": "resolved", "createdAt": 1, "timeoutAt": 90,
            "settledAt": 2, "settlementSeq": 2, "tags": {"workflow:version": "v"},
            "param": codec::encode(&2).unwrap(), "value": codec::encode(&2).unwrap()
        });
        data["references"].as_array_mut().unwrap().push(marker);
        assert_eq!(parse(&data).unwrap().references.len(), 2);
        data["references"][1]["value"] = json!(codec::encode(&1).unwrap());
        assert_eq!(parse(&data).unwrap_err(), CaptureError::Corrupt);
        data = snapshot();
        data["references"][0]["tags"]["workflow:version"] = json!("foreign");
        assert_eq!(parse(&data).unwrap_err(), CaptureError::Corrupt);
    }

    #[test]
    fn checks_child_payload_against_the_recorded_argument_digest() {
        let mut data = snapshot();
        data["references"] = json!([]);
        let args = [codec::encode(&42).unwrap()];
        let child = &mut data["children"][0];
        child["tags"]["workflow:fn"] = json!("charge");
        child["param"] = json!(codec::encode(&args).unwrap());
        assert_eq!(parse(&data).unwrap_err(), CaptureError::InsufficientHistory);
        data["children"][0]["tags"][ARGS_TAG] = json!(ArgsDigest::of(&args).unwrap().as_str());
        parse(&data).unwrap();
        data["children"][0]["param"] = json!({});
        assert_eq!(parse(&data).unwrap_err(), CaptureError::Corrupt);
    }

    #[test]
    fn protected_or_invalid_values_never_reach_diagnostics() {
        for value in [
            json!({"headers":{"durable-nats:key-alias":"sensitive"}}),
            json!({"data": URL_SAFE_NO_PAD.encode(br#"{"ciphertext":"sensitive","alg":"A256GCM"}"#)}),
        ] {
            let mut data = snapshot();
            data["references"][0]["param"] = value;
            let error = parse(&data).unwrap_err();
            assert_eq!(error, CaptureError::Protected);
            assert!(!format!("{error:?} {error}").contains("sensitive"));
        }
        for raw in [
            "sensitive",
            r#"[{"k":"random","v":1.0}]"#,
            r#"[{"k":"random","v":-0.001}]"#,
        ] {
            let mut data = snapshot();
            data["children"][0]["param"]["headers"][JOURNAL_HEADER] = json!(raw);
            assert_eq!(parse(&data).unwrap_err(), CaptureError::Corrupt);
        }
    }

    #[tokio::test]
    async fn reads_only_this_snapshot_without_expiring_timers_or_dispatching_writes() {
        let mut data = snapshot();
        data["references"][0]["tags"] = json!({"workflow:timer":"true"});
        let capture = parse(&data).unwrap();
        let (transport, counters) = capture.transport();
        let client = PromiseClient::new(transport.clone());
        assert!(client.get("approval").await.unwrap().is_pending());
        assert!(matches!(
            client.get("a/run/1").await,
            Err(ClientError::ServerError { code: 404, .. })
        ));
        let mut options = SearchOptions {
            limit: Some(1),
            state: Some("pending".into()),
            ..Default::default()
        };
        let first = client.search(options.clone()).await.unwrap();
        assert_eq!(first.promises[0].id, "a/run");
        options.cursor = first.cursor;
        assert_eq!(
            client.search(options).await.unwrap().promises[0].id,
            "approval"
        );
        let other = Arc::new(Transport::new(counters.clone(), "other"));
        assert!(PromiseClient::new(other).get("approval").await.is_err());
        assert_eq!(counters.reads(), 4);
        for kind in [
            "promise.create",
            "promise.settle",
            "task.suspend",
            "schedule.create",
        ] {
            assert!(matches!(
                transport.send(kind, json!({})).await,
                Err(ClientError::ReplayReadOnly { .. })
            ));
        }
        assert!(transport.subscribe("subject").await.is_err());
        assert!(counters.queue_subscribe("subject", "queue").await.is_err());
        assert_eq!(counters.denied_writes(), 4);
        assert_eq!(counters.denied_subscriptions(), 2);
        assert_eq!(
            counters.connection_state(),
            NetworkConnectionState::Disconnected
        );
        assert!(client.get("approval").await.unwrap().is_pending());
    }
}
