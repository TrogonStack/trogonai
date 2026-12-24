//! `invoke` subcommand: send a raw action envelope and print the reply.

use std::collections::HashMap;

use clap::Args as ClapArgs;
use serde::Serialize;
use serde_json::value::RawValue;

use super::client::{make_envelope, print_response, send, ClientFlags, ClientValue};

#[derive(ClapArgs, Debug)]
#[command(about = "Invoke a function by creating a promise")]
pub struct Args {
    #[command(flatten)]
    pub client: ClientFlags,

    /// Promise ID
    pub promise_id: String,

    /// Function name (required)
    #[arg(short = 'f', long, required = true)]
    pub func: String,

    /// Function argument as JSON value (repeatable)
    #[arg(long, action = clap::ArgAction::Append)]
    pub arg: Vec<String>,

    /// Function arguments as a JSON array (alternative to --arg)
    #[arg(long, default_value = "")]
    pub json_args: String,

    /// Function version
    #[arg(long, default_value_t = 1)]
    pub version: i32,

    /// Promise timeout duration
    #[arg(short = 't', long, default_value = "1h")]
    pub timeout: String,

    /// Invoke target address
    #[arg(long, default_value = "poll://any@default")]
    pub target: String,

    /// Delay before execution
    #[arg(long, default_value = "0s")]
    pub delay: String,
}

pub async fn run(a: Args) -> anyhow::Result<()> {
    let timeout =
        humantime::parse_duration(&a.timeout).map_err(|e| anyhow::anyhow!("--timeout: {e}"))?;
    let delay_dur =
        humantime::parse_duration(&a.delay).map_err(|e| anyhow::anyhow!("--delay: {e}"))?;

    // Build args array from either --arg or --json-args.
    let func_args: Vec<Box<RawValue>> = if !a.json_args.is_empty() {
        serde_json::from_str::<Vec<Box<RawValue>>>(&a.json_args)
            .map_err(|e| anyhow::anyhow!("--json-args: {e}"))?
    } else {
        let mut v = Vec::with_capacity(a.arg.len());
        for raw in &a.arg {
            v.push(
                RawValue::from_string(raw.clone())
                    .map_err(|e| anyhow::anyhow!("--arg {:?}: {e}", raw))?,
            );
        }
        v
    };

    // Encode func/args/version as JSON string for param.data.
    #[derive(Serialize)]
    struct FuncPayload {
        #[serde(rename = "func")]
        func_name: String,
        args: Vec<Box<RawValue>>,
        version: i32,
    }
    let param_data_bytes = serde_json::to_vec(&FuncPayload {
        func_name: a.func,
        args: func_args,
        version: a.version,
    })?;
    let param_data = String::from_utf8(param_data_bytes).unwrap();

    let timeout_at = (chrono::Utc::now()
        + chrono::Duration::from_std(timeout)
            .map_err(|e| anyhow::anyhow!("timeout overflow: {e}"))?)
    .timestamp_millis();

    let mut tags: HashMap<String, String> = HashMap::new();
    tags.insert(durable_nats::protocol::TAG_INVOKE.to_owned(), a.target);
    if !delay_dur.is_zero() {
        let delay_at = (chrono::Utc::now()
            + chrono::Duration::from_std(delay_dur)
                .map_err(|e| anyhow::anyhow!("delay overflow: {e}"))?)
        .timestamp_millis();
        tags.insert(
            durable_nats::protocol::TAG_DELAY.to_owned(),
            delay_at.to_string(),
        );
    }

    #[derive(Serialize)]
    struct Payload {
        id: String,
        #[serde(rename = "timeoutAt")]
        timeout_at: i64,
        param: ClientValue,
        tags: HashMap<String, String>,
    }
    let payload = Payload {
        id: a.promise_id,
        timeout_at,
        param: ClientValue {
            headers: None,
            data: param_data,
        },
        tags,
    };
    let env = make_envelope("promise.create", &payload)?;
    let (resp, err) = send(&a.client.nats_url, &a.client.origin, env).await;
    print_response(resp, err)
}
