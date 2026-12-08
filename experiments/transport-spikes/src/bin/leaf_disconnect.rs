//! Spike 1b: the hub stays up and the leaf's *network* drops.
//!
//! The leaf reaches the hub through a `Link` (a TCP proxy that can be cut). Replication runs both ways:
//!   - HUB_EVENTS (on the hub) sources EVENTS (on the leaf):  leaf -> hub
//!   - LEAF_CMDS  (on the leaf) sources CMDS  (on the hub):   hub  -> leaf
//!
//! Each cycle: cut the link, write on both sides, wait out the outage, restore, then time
//! (a) the leaf reconnecting, (b) each direction catching up.
//!
//! The reconnect fix (prototype): a watcher on the leaf probes the hub's JetStream API
//! (`$JS.hub.API`) every 250 ms. When it flips from failing to answering, the watcher "kicks"
//! both sourced streams with a stream update, so the server rebuilds the source consumers now
//! instead of on its next retry.
//!   KICK=none    no watcher (stock behaviour)
//!   KICK=same    re-apply the identical stream config
//!   KICK=toggle  remove the sources, then add them back (default)
//!
//! HUB_RESTART=1 replaces the link cut with a hub SIGKILL + restart (same port and store):
//! the leaf writes during the outage, the hub writes right after it comes back.
//!
//! ACCOUNTS=1 runs both servers with a real `APP` account and logins instead of no auth. The leaf
//! joins the hub as user `leaf`, and the watcher connects to the leaf as its own user `watcher`:
//!   WATCHER=scoped  may only probe the hub and update the two sourced streams (default)
//!   WATCHER=probe   may only probe the hub, so its kicks are refused
//!   LINK=no-update  the hub denies the leaf's login any hub stream update
//!
//! Usage: leaf_disconnect [outage seconds ...]   (default: 2 10 30 75)

use std::time::{Duration, Instant};

use anyhow::Result;
use async_nats::jetstream::{
    self,
    message::PublishMessage,
    stream::{Config, External, Source},
};
use futures::StreamExt;
use transport_spikes::{EmbeddedNats, Link, ServerSpec, free_port};

async fn count(js: &jetstream::Context, stream: &str) -> u64 {
    match js.get_stream(stream).await {
        Ok(s) => s.get_info().await.map(|i| i.state.messages).unwrap_or(0),
        Err(_) => 0,
    }
}

async fn write(js: &jetstream::Context, prefix: &str, from: u32, to: u32) -> Result<()> {
    for i in from..=to {
        js.send_publish(
            format!("{prefix}.m{i}"),
            PublishMessage::build()
                .payload(format!("{prefix} {i}").into())
                .message_id(format!("{prefix}-{i}")),
        )
        .await?
        .await?;
    }
    Ok(())
}

fn sourced(name: &str, from: &str, domain: &str) -> Config {
    Config {
        name: name.into(),
        sources: Some(vec![Source {
            name: from.into(),
            external: Some(External {
                api_prefix: format!("$JS.{domain}.API"),
                delivery_prefix: None,
            }),
            ..Default::default()
        }]),
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kick {
    None,
    Same,
    Toggle,
}

static FAIL_ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Apply a kick from the stream's *desired* config. Using the desired config, not whatever the
/// server holds now, means a retry after a half-done toggle (sources cleared, restore failed)
/// puts the sources back instead of re-reading the empty list.
async fn kick(js: &jetstream::Context, desired: &Config, mode: Kick) -> Result<()> {
    match mode {
        Kick::None => {}
        Kick::Same => {
            js.update_stream(desired.clone()).await?;
        }
        Kick::Toggle => {
            let mut bare = desired.clone();
            bare.sources = Some(vec![]);
            js.update_stream(bare).await?;
            // KICK_FAIL_ONCE=1 fails the first toggle right after clearing the sources,
            // to exercise the half-done case the retry has to recover from.
            if FAIL_ONCE.swap(false, std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("injected failure after clearing sources");
            }
            js.update_stream(desired.clone()).await?;
        }
    }
    Ok(())
}

/// Runs on the leaf side, which is where an embedded manager lives.
/// `desired` is each sourced stream's intended config: (domain context, config).
fn spawn_watcher(
    leaf_c: async_nats::Client,
    mode: Kick,
    desired: Vec<(bool, Config)>,
    kicked: tokio::sync::mpsc::UnboundedSender<Instant>,
) {
    if mode == Kick::None {
        return;
    }
    let hub_js = jetstream::with_domain(leaf_c.clone(), "hub");
    let leaf_js = jetstream::new(leaf_c);
    tokio::spawn(async move {
        // Start "down" so a cold start also gets a kick on the first successful probe.
        let mut was_up = false;
        loop {
            let up = matches!(
                tokio::time::timeout(Duration::from_millis(300), hub_js.query_account()).await,
                Ok(Ok(_))
            );
            if up && !was_up {
                let mut ok = true;
                for (on_hub, cfg) in &desired {
                    let js = if *on_hub { &hub_js } else { &leaf_js };
                    if let Err(e) = kick(js, cfg, mode).await {
                        eprintln!("  kick {} failed, will retry: {e}", cfg.name);
                        ok = false;
                    }
                }
                if !ok {
                    // Stay "down" so the next probe tries the whole kick again.
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                }
                let _ = kicked.send(Instant::now());
            }
            was_up = up;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
}

fn fmt(d: Option<Duration>) -> String {
    d.map(|d| format!("{d:.2?}"))
        .unwrap_or_else(|| "TIMEOUT".into())
}

#[tokio::main]
async fn main() -> Result<()> {
    let outages: Vec<u64> = {
        let a: Vec<u64> = std::env::args()
            .skip(1)
            .filter_map(|s| s.parse().ok())
            .collect();
        if a.is_empty() { vec![2, 10, 30, 75] } else { a }
    };
    let tmp = tempfile::tempdir()?;

    let accounts = std::env::var("ACCOUNTS").is_ok();
    let watcher_perms = std::env::var("WATCHER").unwrap_or_else(|_| "scoped".into());
    let link_perms = std::env::var("LINK").unwrap_or_else(|_| "open".into());

    let mut hub = ServerSpec::new("hub", tmp.path());
    hub.domain = Some("hub".into());
    if accounts {
        let link = match link_perms.as_str() {
            "no-update" => {
                let deny = r#"{ allow: ">", deny: "$JS.hub.API.STREAM.UPDATE.>" }"#;
                format!(", permissions: {{ publish: {deny}, subscribe: {deny} }}")
            }
            _ => String::new(),
        };
        hub.extra = format!(
            "accounts {{\n  APP {{\n    jetstream: enabled\n    users: [\n      {{ user: app, password: app }}\n      {{ user: leaf, password: leaf{link} }}\n    ]\n  }}\n}}\n"
        );
        hub.client_auth = Some("app:app".into());
    }
    let hub_leaf_port = free_port();
    hub.leaf_listen = Some(hub_leaf_port);
    let link = Link::start(hub_leaf_port).await?;
    let advertise = std::env::var("NO_ADVERTISE_FIX").is_err();
    if advertise {
        hub.leaf_advertise = Some(link.port);
    }
    let mut hub = Some(EmbeddedNats::start(hub).await?);
    let restart = std::env::var("HUB_RESTART").is_ok();
    let mut leaf = ServerSpec::new("leaf", tmp.path());
    leaf.domain = Some("leaf".into());
    leaf.leaf_remote = Some(link.port);
    if accounts {
        let allow = match watcher_perms.as_str() {
            "probe" => r#"["$JS.hub.API.INFO"]"#,
            _ => {
                r#"["$JS.hub.API.INFO", "$JS.hub.API.STREAM.UPDATE.HUB_EVENTS", "$JS.API.STREAM.UPDATE.LEAF_CMDS"]"#
            }
        };
        leaf.extra = format!(
            "accounts {{\n  APP {{\n    jetstream: enabled\n    users: [\n      {{ user: app, password: app }}\n      {{ user: watcher, password: watcher, permissions: {{ publish: {{ allow: {allow} }}, subscribe: {{ allow: [\"_INBOX.>\"] }} }} }}\n    ]\n  }}\n}}\n"
        );
        leaf.client_auth = Some("app:app".into());
        leaf.leaf_remote_auth = Some(("leaf:leaf".into(), "APP".into()));
    }
    let leaf = EmbeddedNats::start(leaf).await?;

    let leaf_c = leaf.connect().await?;
    let hub_c = hub.as_ref().expect("hub").connect().await?;
    let leaf_js = jetstream::new(leaf_c.clone());
    let hub_js = jetstream::new(hub_c.clone());

    let local = |n: &str, s: &str| Config {
        name: n.into(),
        subjects: vec![s.into()],
        ..Default::default()
    };
    leaf_js.create_stream(local("EVENTS", "events.>")).await?;
    hub_js.create_stream(local("CMDS", "cmds.>")).await?;
    hub_js
        .create_stream(sourced("HUB_EVENTS", "EVENTS", "leaf"))
        .await?;
    leaf_js
        .create_stream(sourced("LEAF_CMDS", "CMDS", "hub"))
        .await?;

    let mut sub = leaf_c.subscribe("svc.echo").await?;
    let r = leaf_c.clone();
    tokio::spawn(async move {
        while let Some(m) = sub.next().await {
            if let Some(reply) = m.reply {
                let _ = r.publish(reply, m.payload).await;
            }
        }
    });
    leaf_c.flush().await?;

    let hub_reaches_leaf = || async {
        matches!(
            tokio::time::timeout(
                Duration::from_millis(500),
                hub_c.request("svc.echo", "x".into())
            )
            .await,
            Ok(Ok(_))
        )
    };
    while !hub_reaches_leaf().await {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Warm up: one round each way while online.
    write(&leaf_js, "events", 1, 5).await?;
    write(&hub_js, "cmds", 1, 5).await?;
    let t = Instant::now();
    while count(&hub_js, "HUB_EVENTS").await < 5 || count(&leaf_js, "LEAF_CMDS").await < 5 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    println!("online: both directions replicated in {:?}", t.elapsed());

    let mode = match std::env::var("KICK").as_deref() {
        Ok("none") => Kick::None,
        Ok("same") => Kick::Same,
        _ => Kick::Toggle,
    };
    if std::env::var("KICK_FAIL_ONCE").is_ok() {
        // Arm it after the cold-start kick, so it hits the first reconnect.
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let (kick_tx, mut kick_rx) = tokio::sync::mpsc::unbounded_channel();
    let desired = vec![
        (true, sourced("HUB_EVENTS", "EVENTS", "leaf")),
        (false, sourced("LEAF_CMDS", "CMDS", "hub")),
    ];
    let watcher_c = if accounts {
        let c = leaf.connect_as(Some("watcher:watcher")).await?;
        // The scoped watcher must not be able to touch any other stream.
        let other = tokio::time::timeout(
            Duration::from_secs(3),
            jetstream::with_domain(c.clone(), "hub").update_stream(local("CMDS", "cmds.>")),
        )
        .await;
        let refused = !matches!(other, Ok(Ok(_)));
        println!(
            "accounts: WATCHER={watcher_perms} LINK={link_perms}; watcher refused an update to CMDS: {refused}"
        );
        c
    } else {
        leaf_c.clone()
    };
    spawn_watcher(watcher_c, mode, desired, kick_tx);
    println!("reconnect fix: KICK={mode:?}\n");

    println!(
        "outage | during cut: leaf local req / hub->leaf req | writes acked | reconnect | kicked at | leaf->hub caught up | hub->leaf caught up | exact"
    );
    let mut n = 5u32;
    if std::env::var("KICK_FAIL_ONCE").is_ok() {
        tokio::time::sleep(Duration::from_secs(1)).await;
        FAIL_ONCE.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    for secs in outages {
        // Drop kicks from earlier (the cold-start kick, or a late one) so this row only reports its own.
        while kick_rx.try_recv().is_ok() {}
        let mut hub_spec = None;
        if restart {
            hub_spec = Some(hub.take().expect("hub running").crash().await);
        } else {
            link.cut();
        }
        let cut_at = Instant::now();
        tokio::time::sleep(Duration::from_millis(300)).await;

        let local_ok = matches!(
            tokio::time::timeout(
                Duration::from_millis(500),
                leaf_c.request("svc.echo", "x".into())
            )
            .await,
            Ok(Ok(_))
        );
        let remote = match tokio::time::timeout(
            Duration::from_millis(500),
            hub_c.request("svc.echo", "x".into()),
        )
        .await
        {
            Ok(Ok(_)) => "ok".to_string(),
            Ok(Err(e)) => format!("{:?}", e.kind()),
            Err(_) => "timeout".into(),
        };
        let t = Instant::now();
        write(&leaf_js, "events", n + 1, n + 10).await?;
        if !restart {
            write(&hub_js, "cmds", n + 1, n + 10).await?;
        }
        let acked = t.elapsed();
        let hub_from = n + 1;
        n += 10;

        let rest = Duration::from_secs(secs).saturating_sub(cut_at.elapsed());
        tokio::time::sleep(rest).await;
        let t0;
        if let Some(spec) = hub_spec {
            t0 = Instant::now();
            hub = Some(EmbeddedNats::start(spec).await?);
            // The hub client reconnects on its own; retry until the hub's writes land.
            loop {
                if write(&hub_js, "cmds", hub_from, n).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        } else {
            let leaked = count(&hub_js, "HUB_EVENTS").await >= n as u64
                || count(&leaf_js, "LEAF_CMDS").await >= n as u64;
            if leaked {
                println!("  !! data replicated during the cut: the link was not really down");
            }
            link.restore();
            t0 = Instant::now();
        }

        let limit = Duration::from_secs(120);
        let (mut reconnect, mut up, mut down) = (None, None, None);
        while t0.elapsed() < limit && (reconnect.is_none() || up.is_none() || down.is_none()) {
            if reconnect.is_none() && hub_reaches_leaf().await {
                reconnect = Some(t0.elapsed());
            }
            if up.is_none() && count(&hub_js, "HUB_EVENTS").await >= n as u64 {
                up = Some(t0.elapsed());
            }
            if down.is_none() && count(&leaf_js, "LEAF_CMDS").await >= n as u64 {
                down = Some(t0.elapsed());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut kicked = None;
        if mode != Kick::None
            && let Ok(Some(at)) = tokio::time::timeout(Duration::from_secs(3), kick_rx.recv()).await
        {
            kicked = Some(at.saturating_duration_since(t0));
        }
        while let Ok(at) = kick_rx.try_recv() {
            kicked = Some(at.saturating_duration_since(t0));
        }
        // Duplicates would show up as more messages than were written.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let exact = count(&hub_js, "HUB_EVENTS").await == n as u64
            && count(&leaf_js, "LEAF_CMDS").await == n as u64;
        println!(
            "{:>5}s | {:<5} / {:<14} | 20 in {:>8.2?} | {:>9} | {:>9} | {:>19} | {:>19} | {}",
            secs,
            local_ok,
            remote,
            acked,
            fmt(reconnect),
            kicked
                .map(|d| format!("{d:.2?}"))
                .unwrap_or_else(|| "-".into()),
            fmt(up),
            fmt(down),
            exact
        );
    }
    Ok(())
}
