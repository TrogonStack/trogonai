use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::Mutex;

use super::{Vx, VxError};

type Generation = (u64, bool);
type MachineLock = Arc<Mutex<Option<Generation>>>;

// Assignments are drained on worker restart. A generation belongs to one live machine only.
#[derive(Default)]
pub(crate) struct Transitions(Mutex<HashMap<String, MachineLock>>);

impl Transitions {
    pub(crate) async fn forget(&self, machine: &str) {
        self.0.lock().await.remove(machine);
    }

    pub(crate) async fn apply(&self, api: &Vx, machine: &str, transition: Transition) -> Result<(), VxError> {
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
pub(crate) enum Transition {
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

#[cfg(all(test, unix))]
mod tests;
