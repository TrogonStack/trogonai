//! A reply publisher whose runtime stalls between its decision and its publication.
//!
//! `store_cutoff.py` drives this with async-nats, the platform's client. It checks whether a reply
//! decided before a broker-side fence still reaches subscribers after the client reconnects.
use std::error::Error;
use std::io::BufRead;
use std::path::PathBuf;
use std::time::Duration;

use super::store::Audience;

#[derive(clap::Args)]
pub(super) struct Options {
    url: String,
    /// A `.creds` file holding the reader's user JWT and seed, for an operator-mode broker.
    #[arg(long, conflicts_with_all = ["user", "password"])]
    credentials: Option<PathBuf>,
    #[arg(long, requires = "password")]
    user: Option<String>,
    #[arg(long, requires = "user")]
    password: Option<String>,
}

#[derive(serde::Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event<'a> {
    Decided {
        audience: &'a str,
        client: u64,
        server: &'a str,
    },
    Published {
        audience: &'a str,
    },
    PublishFailed {
        error: String,
    },
}

#[derive(serde::Serialize)]
struct Reply<'a> {
    audience: &'a str,
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the harness reads this reader's events from stdout")
)]
fn emit(event: &Event<'_>) -> serde_json::Result<()> {
    println!("{}", serde_json::to_string(event)?);
    Ok(())
}

pub(super) async fn run(options: Options) -> Result<(), Box<dyn Error>> {
    // The reader decides under the initial Public policy, before the revocation it races.
    let audience = Audience::Public.name();
    let connect = match (options.credentials, options.user, options.password) {
        (Some(credentials), _, _) => async_nats::ConnectOptions::with_credentials_file(credentials).await?,
        (None, Some(user), Some(password)) => async_nats::ConnectOptions::with_user_and_password(user, password),
        _ => async_nats::ConnectOptions::new(),
    };
    let client = connect.connect(options.url).await?;
    let info = client.server_info();
    emit(&Event::Decided {
        audience,
        client: info.client_id,
        server: &info.server_id,
    })?;
    // A blocking read on the current-thread runtime stops every task, as a paused process would.
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    // Yield once after waking, so the client can notice the closed connection and reconnect.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let body = serde_json::to_vec(&Reply { audience })?;
    let sent: Result<(), Box<dyn Error>> = async {
        client.publish("reply", body.into()).await?;
        tokio::time::timeout(Duration::from_secs(10), client.flush()).await??;
        Ok(())
    }
    .await;
    let outcome = match sent {
        Ok(()) => Event::Published { audience },
        Err(error) => Event::PublishFailed {
            error: error.to_string(),
        },
    };
    emit(&outcome)?;
    Ok(())
}
