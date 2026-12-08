#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrashAfter {
    SourceAdmission,
    ThreadFence,
    Permit,
    DestinationDecision,
}

tokio::task_local! {
    pub static INTERRUPT: CrashAfter;
}

pub(super) fn checkpoint(point: CrashAfter) -> anyhow::Result<()> {
    if INTERRUPT.try_with(|active| *active == point).unwrap_or(false) {
        anyhow::bail!("simulated transfer interruption at {point:?}");
    }
    Ok(())
}
