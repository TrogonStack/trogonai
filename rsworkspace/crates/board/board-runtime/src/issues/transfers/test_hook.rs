use std::sync::Arc;
use tokio::sync::{Barrier, mpsc::Sender};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrashAfter {
    SourceAdmission,
    ThreadFence,
    Permit,
    DestinationDecision,
    GraphCopy,
    SourceLock,
    SourceRejected,
    StagesSealed,
    ContentCopied,
}

tokio::task_local! {
    pub static INTERRUPT: CrashAfter;
    pub static BOUND_REPLY: (Sender<String>, Arc<Barrier>);
}

pub(super) fn checkpoint(point: CrashAfter) -> anyhow::Result<()> {
    if INTERRUPT.try_with(|active| *active == point).unwrap_or(false) {
        anyhow::bail!("simulated transfer interruption at {point:?}");
    }
    Ok(())
}

pub(crate) async fn connector_bound(id: &str) -> anyhow::Result<()> {
    if let Ok((ids, barrier)) = BOUND_REPLY.try_with(Clone::clone) {
        ids.send(id.to_owned()).await?;
        barrier.wait().await;
    }
    Ok(())
}
