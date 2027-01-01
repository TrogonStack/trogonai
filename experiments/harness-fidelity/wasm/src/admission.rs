//! The loader supplies a trusted registration and artifact pin separately
//! from the portable plan. A checkpoint cannot select its own configuration.
use crate::{
    Checkpoint, Settings,
    plan::{self, Registration},
};
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preparation {
    registration: Registration,
    session: String,
    cwd: String,
    artifact: String,
}

pub fn prepare(data: &str) -> Result<Value> {
    let request: Preparation = serde_json::from_slice(&hex::decode(data)?)?;
    let bytes = plan::encode(
        &request.registration,
        &request.session,
        &request.cwd,
        &request.artifact,
    )?;
    Ok(json!({"plan":hex::encode(bytes)}))
}

pub struct Admission {
    pub settings: Settings,
    pub checkpoint: Option<Checkpoint>,
}

impl Admission {
    pub fn open(
        reg: &Registration,
        session: &str,
        cwd: &str,
        artifact: &str,
        wire: &str,
        checkpoint: Option<String>,
        receipt: Option<String>,
    ) -> Result<Self> {
        let settings =
            plan::admit(&hex::decode(wire)?, reg, session, cwd, artifact).map_err(|_| {
                anyhow::anyhow!(
                    "agent configuration or execution plan differs from the registered trial"
                )
            })?;
        let checkpoint = match (checkpoint, receipt) {
            (Some(blob), Some(digest)) => {
                let saved = Checkpoint::unpack(&blob, &digest)?;
                ensure!(saved.plan == wire, "checkpoint belongs to another plan");
                Some(saved)
            }
            (None, None) => None,
            _ => bail!("incomplete checkpoint"),
        };
        Ok(Self {
            settings,
            checkpoint,
        })
    }
}
