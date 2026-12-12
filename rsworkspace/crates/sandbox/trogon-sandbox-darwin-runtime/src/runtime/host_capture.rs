use crate::cpu_budget::CaptureBudget;
use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::process::{Child, ChildStdin};
use tokio::sync::Mutex;
use tokio::time::Instant;

pub(super) trait SnapshotHost {
    type Input: AsyncWrite + Unpin;
    fn snapshot_input(&mut self) -> Option<&mut Self::Input>;
}
impl SnapshotHost for Child {
    type Input = ChildStdin;
    fn snapshot_input(&mut self) -> Option<&mut Self::Input> {
        self.stdin.as_mut()
    }
}

#[derive(Deserialize)]
#[serde(from = "String")]
enum Refusal {
    GuestBusy,
    Rejected(String),
}
impl From<String> for Refusal {
    fn from(value: String) -> Self {
        match value.as_str() {
            "guest_busy" => Self::GuestBusy,
            _ => Self::Rejected(value),
        }
    }
}
#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum CaptureEvent {
    SnapshotSaved { id: String },
    SnapshotRefused { id: String, reason: Refusal },
}

pub(super) async fn request<H: SnapshotHost, R: AsyncBufRead + Unpin>(
    child: &Mutex<H>,
    events: &mut R,
    id: &str,
    request: &[u8],
    budget: &CaptureBudget,
    deadline: Instant,
) -> Result<()> {
    budget
        .run(async {
            let mut child = child.lock().await;
            let stdin = child.snapshot_input().context("host command pipe closed")?;
            tokio::time::timeout_at(deadline, async {
                loop {
                    stdin.write_all(request).await?;
                    loop {
                        let mut line = Vec::new();
                        (&mut *events).take(4097).read_until(b'\n', &mut line).await?;
                        ensure!(
                            line.len() <= 4096 && line.last() == Some(&b'\n'),
                            "invalid host snapshot response"
                        );
                        match serde_json::from_slice::<CaptureEvent>(&line)? {
                            CaptureEvent::SnapshotSaved { id: returned } if returned == id => {
                                return Ok::<_, anyhow::Error>(());
                            }
                            CaptureEvent::SnapshotRefused {
                                id: returned,
                                reason: Refusal::GuestBusy,
                            } if returned == id => break,
                            CaptureEvent::SnapshotRefused {
                                id: returned,
                                reason: Refusal::Rejected(reason),
                            } if returned == id => bail!("host refused cold disk capture: {reason}"),
                            _ => continue,
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .context("cold disk capture deadline elapsed")?
        })
        .await
}

#[cfg(test)]
mod tests;
