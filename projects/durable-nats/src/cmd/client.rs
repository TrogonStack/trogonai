//! Shared client helpers: envelope building, NATS request/reply, and response printing.

use std::collections::HashMap;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

// ---- Wire types ----

#[derive(Debug, Serialize, Deserialize)]
pub struct Envelope {
    pub kind: String,
    pub head: Head,
    pub data: Box<RawValue>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Head {
    #[serde(rename = "corrId")]
    pub corr_id: String,
    pub version: String,
    #[serde(
        rename = "workflow:origin",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub origin: String,
    #[serde(skip_serializing_if = "is_zero_i32", default)]
    pub status: i32,
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

#[derive(Debug, Serialize)]
pub struct ClientAction {
    pub kind: String,
    pub data: Box<RawValue>,
}

#[derive(Debug, Serialize)]
pub struct ClientValue {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub data: String,
}

// ---- Helpers ----

/// Generates a 32-hex-char correlation ID from 16 random bytes encoded as lowercase hex.
pub fn new_client_corr_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

/// Builds an `Envelope` with the given kind and a serializable payload.
pub fn make_envelope(kind: &str, payload: &impl Serialize) -> anyhow::Result<Envelope> {
    let data_bytes = serde_json::to_vec(payload)?;
    let raw = serde_json::value::RawValue::from_string(String::from_utf8(data_bytes).unwrap())?;
    Ok(Envelope {
        kind: kind.to_owned(),
        head: Head {
            corr_id: String::new(),
            version: String::new(),
            origin: String::new(),
            status: 0,
        },
        data: raw,
    })
}

/// Sends `req` to the durable-nats request subject for `origin` and waits up to 30
/// seconds for a reply.  Always returns the envelope (even on error) so the
/// caller can pass both to `print_response`.
pub async fn send(
    nats_url: &str,
    origin: &str,
    mut req: Envelope,
) -> (Envelope, Option<anyhow::Error>) {
    let nc = match async_nats::connect(nats_url).await {
        Ok(c) => c,
        Err(e) => {
            return (empty_envelope(), Some(anyhow::anyhow!("connect: {e}")));
        }
    };

    let inbox = nc.new_inbox();
    let mut sub = match nc.subscribe(inbox.clone()).await {
        Ok(s) => s,
        Err(e) => {
            return (empty_envelope(), Some(anyhow::anyhow!("subscribe: {e}")));
        }
    };

    req.head.corr_id = new_client_corr_id();
    req.head.version = durable_nats::protocol::VERSION.to_string();
    req.head.origin = origin.to_owned();

    let body = match serde_json::to_vec(&req) {
        Ok(b) => b,
        Err(e) => {
            return (empty_envelope(), Some(anyhow::anyhow!("serialize: {e}")));
        }
    };

    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    let subject = durable_nats::stream::publish_subject(origin);
    if let Err(e) = nc.publish_with_headers(subject, headers, body.into()).await {
        return (empty_envelope(), Some(anyhow::anyhow!("publish: {e}")));
    }

    let msg = match tokio::time::timeout(std::time::Duration::from_secs(30), sub.next()).await {
        Ok(Some(m)) => m,
        Ok(None) => {
            return (
                empty_envelope(),
                Some(anyhow::anyhow!("subscription closed before reply")),
            );
        }
        Err(_) => {
            return (
                empty_envelope(),
                Some(anyhow::anyhow!("reply timeout after 30s")),
            );
        }
    };

    let env: Envelope = match serde_json::from_slice(&msg.payload) {
        Ok(e) => e,
        Err(e) => {
            return (empty_envelope(), Some(anyhow::anyhow!("decode reply: {e}")));
        }
    };

    nc.flush().await.ok();

    if env.head.status >= 400 {
        let err = anyhow::anyhow!("server error: status {}", env.head.status);
        return (env, Some(err));
    }

    (env, None)
}

fn empty_envelope() -> Envelope {
    Envelope {
        kind: String::new(),
        head: Head {
            corr_id: String::new(),
            version: String::new(),
            origin: String::new(),
            status: 0,
        },
        data: RawValue::from_string("null".to_owned()).unwrap(),
    }
}

/// Prints the response envelope as 2-space-indented JSON.
/// On error with a non-empty kind, the envelope is printed to stderr before
/// returning the error. On success the envelope is printed to stdout.
pub fn print_response(resp: Envelope, err: Option<anyhow::Error>) -> anyhow::Result<()> {
    if let Some(e) = err {
        if !resp.kind.is_empty() {
            let b = serde_json::to_string_pretty(&resp).unwrap_or_default();
            eprintln!("{b}");
        }
        return Err(e);
    }
    let b = serde_json::to_string_pretty(&resp).unwrap_or_default();
    println!("{b}");
    Ok(())
}

/// Parses `key=value` strings into a map. An entry without `=` maps to an empty value.
pub fn parse_key_values(ss: &[String]) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for s in ss {
        if let Some((k, v)) = s.split_once('=') {
            m.insert(k.to_owned(), v.to_owned());
        } else {
            m.insert(s.clone(), String::new());
        }
    }
    m
}

/// Shared NATS + origin flags embedded into every leaf subcommand.
#[derive(clap::Args, Debug, Clone)]
pub struct ClientFlags {
    /// NATS server URL
    #[arg(long, global = true, default_value = "nats://127.0.0.1:4222")]
    pub nats_url: String,

    /// Request origin
    #[arg(long, global = true, default_value = "default")]
    pub origin: String,
}
