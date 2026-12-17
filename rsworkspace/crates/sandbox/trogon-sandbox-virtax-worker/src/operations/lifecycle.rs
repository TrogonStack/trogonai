use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde::Deserialize;
use tokio::sync::Mutex;
use trogon_sandbox_contract::{
    LeaseId, SandboxFreezeResponse, SandboxSuspendRequest, SandboxSuspendResponse, SandboxWakeRequest,
    SandboxWakeResponse, SuspendLevel,
};
use trogon_sandbox_protocol::VerbScope;

use super::{Refusal, decode, encode};
use crate::provider::Provider;
use crate::vx::{Vx, VxError};

type Generation = (u64, bool);
type MachineLock = Arc<Mutex<Option<Generation>>>;

// Assignments are drained on worker restart. A generation belongs to one live machine only.
#[derive(Default)]
pub(crate) struct Transitions(Mutex<HashMap<String, MachineLock>>);

impl Transitions {
    pub(crate) async fn forget(&self, machine: &str) {
        self.0.lock().await.remove(machine);
    }

    async fn apply(&self, api: &Vx, machine: &str, transition: Transition) -> Result<(), VxError> {
        let lock = self.0.lock().await.entry(machine.to_owned()).or_default().clone();
        let mut last = lock.lock().await;
        // Waking finishes its generation. A delayed suspend must never put it back to sleep.
        let generation = transition.generation();
        if generation.is_some_and(|next| last.is_some_and(|prior| next <= prior)) {
            return Ok(());
        }
        transition.run(api, machine).await?;
        if generation.is_some() {
            *last = generation;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Transition {
    Pause,
    Resume,
    Hibernate(u64),
    Wake(u64),
}

#[derive(Deserialize)]
struct Arrived {
    machine: String,
    phase: String,
}

#[derive(Deserialize)]
struct Current {
    id: String,
    phase: String,
    wanted: String,
}

impl Transition {
    fn generation(self) -> Option<Generation> {
        match self {
            Self::Pause | Self::Resume => None,
            Self::Hibernate(generation) => Some((generation, false)),
            Self::Wake(generation) => Some((generation, true)),
        }
    }

    async fn run(self, api: &Vx, machine: &str) -> Result<(), VxError> {
        let (action, target) = match self {
            Self::Pause => ("pause", "paused"),
            Self::Resume => ("resume", "running"),
            Self::Hibernate(_) => ("hibernate", "hibernated"),
            Self::Wake(_) => ("wake", "running"),
        };
        let result = api
            .control(&["machine", action, machine, "--wait"], Duration::from_secs(90))
            .await;
        match result {
            Ok(bytes) => {
                let arrived: Arrived = serde_json::from_slice(&bytes).map_err(|_| VxError::Unconfirmed)?;
                if arrived.machine != machine || arrived.phase != target {
                    return Err(VxError::Unconfirmed);
                }
                Ok(())
            }
            Err(VxError::Failed(4)) => {
                let bytes = api
                    .control(&["machine", "get", machine], Duration::from_secs(10))
                    .await
                    .map_err(|_| VxError::Unconfirmed)?;
                let current: Current = serde_json::from_slice(&bytes).map_err(|_| VxError::Unconfirmed)?;
                if current.id != machine {
                    return Err(VxError::Unconfirmed);
                }
                if current.wanted != target {
                    return Err(VxError::Failed(4));
                }
                if current.phase != target {
                    return Err(VxError::Unconfirmed);
                }
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

pub(super) async fn handle(
    provider: &Provider,
    lease: &LeaseId,
    scope: &VerbScope,
    verb: &str,
    payload: &[u8],
) -> serde_json::Result<Option<Bytes>> {
    let machine = match provider.machine_for(lease, scope).await {
        Ok(machine) => machine,
        Err(error) => return encode(&Refusal::Denied(error.denial(lease))).map(Some),
    };
    let transition = match verb {
        "pause" => Transition::Pause,
        "resume" => Transition::Resume,
        "suspend" => {
            let request: SandboxSuspendRequest = decode(payload)?;
            if request.level != SuspendLevel::Memory {
                return encode(&SandboxSuspendResponse::Unsupported).map(Some);
            }
            Transition::Hibernate(request.generation)
        }
        _ => {
            let request: SandboxWakeRequest = decode(payload)?;
            if request.level != SuspendLevel::Memory || request.artifact.is_some() {
                return encode(&SandboxWakeResponse::Unsupported).map(Some);
            }
            Transition::Wake(request.generation)
        }
    };
    let response = match provider.transitions.apply(&provider.api, &machine, transition).await {
        Ok(()) => match transition {
            Transition::Pause | Transition::Resume => encode(&SandboxFreezeResponse::Done),
            Transition::Hibernate(_) => encode(&SandboxSuspendResponse::Done {
                artifact: None,
                artifact_bytes: None,
            }),
            Transition::Wake(_) => encode(&SandboxWakeResponse::Done),
        },
        Err(error @ (VxError::Spawn | VxError::Failed(2..=6))) => encode(&Refusal::Denied(
            crate::provider_error::ProviderError::from(error).denial(lease),
        )),
        // A denial would roll back the broker record while the machine may be transitioning.
        Err(_) => return Ok(None),
    };
    response.map(Some)
}

#[cfg(all(test, unix))]
mod tests {
    use super::{Transition, Transitions};
    use crate::operations::fake_vx;
    use crate::vx::VxError;

    #[tokio::test]
    async fn wake_fences_duplicate_and_stale_dormancy_operations_per_machine() -> anyhow::Result<()> {
        let (directory, api) = fake_vx(
            r#"
test "$1 $4 $5" = "machine --wait --json"
echo "$2 $3" >> "$0.calls"
case "$2" in
    hibernate) target=hibernated ;;
    wake) target=running ;;
    *) exit 2 ;;
esac
printf '{"machine":"%s","phase":"%s"}\n' "$3" "$target"
"#,
        )?;
        let transitions = Transitions::default();
        for op in [
            Transition::Hibernate(1),
            Transition::Hibernate(1),
            Transition::Wake(1),
            Transition::Hibernate(1),
            Transition::Hibernate(2),
            Transition::Wake(1),
        ] {
            transitions.apply(&api, "mch_a", op).await?;
        }
        transitions.apply(&api, "mch_b", Transition::Hibernate(1)).await?;
        let calls = std::fs::read_to_string(directory.path().join("vx.calls"))?;
        assert_eq!(calls, "hibernate mch_a\nwake mch_a\nhibernate mch_a\nhibernate mch_b\n");
        Ok(())
    }

    #[tokio::test]
    async fn repeated_pause_requires_matching_current_and_wanted_phase() -> anyhow::Result<()> {
        let (_directory, api) = fake_vx(
            r#"
case "$*" in
    'machine pause mch_a --wait --json'|'machine resume mch_a --wait --json') exit 4 ;;
    'machine get mch_a --json') echo '{"id":"mch_a","phase":"paused","wanted":"paused"}' ;;
    *) exit 2 ;;
esac
"#,
        )?;
        Transition::Pause.run(&api, "mch_a").await?;
        assert!(matches!(
            Transition::Resume.run(&api, "mch_a").await,
            Err(VxError::Failed(4))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn wrong_machine_or_unsettled_phase_never_confirms_a_transition() -> anyhow::Result<()> {
        let (_directory, api) = fake_vx(r#"echo '{"machine":"mch_b","phase":"running"}'"#)?;
        assert!(matches!(
            Transition::Resume.run(&api, "mch_a").await,
            Err(VxError::Unconfirmed)
        ));
        assert!(matches!(
            Transition::Pause.run(&api, "mch_b").await,
            Err(VxError::Unconfirmed)
        ));
        Transition::Resume.run(&api, "mch_b").await?;
        Ok(())
    }
}
