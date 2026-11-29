//! Forgetting thread conversations that have gone quiet.
//!
//! On a platform with threads every exchange is a conversation of its own, with
//! an agent session, a binding and a record, and nothing in a turn ever lets
//! one go: only `/new` does, which a finished thread never sees. So the bridge
//! sweeps for threads quiet longer than its [`ThreadIdleTtl`] and forgets them.
//! A chat's own conversation is left alone: one per chat, it is bounded by
//! the chats there are.

#[cfg(test)]
mod tests;

use std::convert::Infallible;

use tracing::{info, warn};
use trogon_channel::{AgentPort, ChannelStore, Forgotten, ReleaseReason};

use crate::BufferedRenderClient;
use crate::live_reply::interval_after;
use crate::pipeline::now_unix;
use crate::thread_idle_ttl::ThreadIdleTtl;

/// Sweep for idle threads every [`ThreadIdleTtl::sweep_every`], for as long
/// as the bridge runs.
pub(crate) async fn forget_idle_threads<P: AgentPort>(
    store: &ChannelStore,
    port: &P,
    renderer: &BufferedRenderClient,
    ttl: ThreadIdleTtl,
) -> Infallible {
    let mut sweeps = interval_after(ttl.sweep_every());
    loop {
        sweeps.tick().await;
        sweep(store, port, renderer, ttl, now_unix()).await;
    }
}

/// One sweep at `now` (Unix seconds); returns how many threads it forgot.
///
/// A thread is forgotten before its session is released, and only if its
/// binding is still as it was found: a thread that came back to life between
/// the two keeps its session. A failure is logged and left for the next sweep.
pub(crate) async fn sweep<P: AgentPort>(
    store: &ChannelStore,
    port: &P,
    renderer: &BufferedRenderClient,
    ttl: ThreadIdleTtl,
    now: i64,
) -> usize {
    let idle_since = now.saturating_sub(i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX));
    let idle = match store.idle_threads(idle_since).await {
        Ok(idle) => idle,
        Err(e) => {
            warn!(error = %e, "Failed to look for idle threads; trying again next sweep");
            return 0;
        }
    };
    let mut forgotten = 0;
    for thread in idle {
        match store.forget_thread(&thread).await {
            Ok(Forgotten::Forgotten) => {
                forgotten += 1;
                if let Some(session) = &thread.record.current_session {
                    renderer.discard(session.as_str());
                    let release = port.release_session(session, ReleaseReason::Idle).await;
                    info!(
                        thread = thread.binding(),
                        session = %session,
                        cancelled = ?release.cancelled,
                        closed = ?release.closed,
                        "Forgot an idle thread and released its session"
                    );
                } else {
                    info!(thread = thread.binding(), "Forgot an idle thread");
                }
            }
            Ok(Forgotten::Revived) => {}
            Err(e) => {
                warn!(error = %e, thread = thread.binding(), "Failed to forget an idle thread; trying again next sweep")
            }
        }
    }
    forgotten
}
