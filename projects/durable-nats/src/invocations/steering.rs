use super::{normalize_payload, Value};
use crate::signals::payload_hash;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

const MAX_PENDING: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Instruction {
    sequence: u32,
    instruction_id: String,
    instruction: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Steering {
    pending: VecDeque<Instruction>,
    accepted: HashMap<String, String>,
    acknowledged: u32,
    read_through: u32,
}

impl Steering {
    pub fn unused(&self) -> bool {
        self.accepted.is_empty()
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    pub fn enqueue(
        &mut self,
        id: String,
        payload: Value,
        terminal: bool,
    ) -> Result<(), &'static str> {
        let instruction = normalize_payload(payload);
        let fingerprint = payload_hash(&instruction);
        if let Some(previous) = self.accepted.get(&id) {
            return if *previous == fingerprint {
                Ok(())
            } else {
                Err("instruction_conflict")
            };
        }
        if terminal {
            return Err("invocation_finished");
        }
        if self.pending.len() >= MAX_PENDING {
            return Err("instruction_limit");
        }
        let sequence = self
            .acknowledged
            .checked_add(self.pending.len() as u32 + 1)
            .ok_or("sequence_exhausted")?;
        self.accepted.insert(id.clone(), fingerprint);
        self.pending.push_back(Instruction {
            sequence,
            instruction_id: id,
            instruction,
        });
        Ok(())
    }

    pub fn begin_lease(&mut self) {
        self.read_through = 0;
    }

    pub fn read(&mut self) -> &VecDeque<Instruction> {
        self.read_through = self
            .pending
            .back()
            .map_or(self.acknowledged, |last| last.sequence);
        &self.pending
    }

    pub fn prefix(&self, through: Option<u32>) -> Option<usize> {
        match through {
            None | Some(0) => Some(0),
            Some(sequence) if (self.acknowledged..=self.read_through).contains(&sequence) => {
                Some((sequence - self.acknowledged) as usize)
            }
            _ => None,
        }
    }

    pub fn acknowledge(&mut self, prefix: usize) {
        self.acknowledged += prefix as u32;
        self.pending.drain(..prefix);
    }
}
