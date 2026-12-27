use super::{err, ok, ActorAddress, ActorStatus, Entry, Inbox, Json, LocalState, Value, KIND};
use crate::objects::ActorInspectionEntry;
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};

fn target(origin: &str, child: &ActorAddress) -> String {
    json!([origin, child.name, child.key]).to_string()
}

fn lookup<'a>(inbox: &'a Inbox, id: &str) -> Option<&'a Entry> {
    inbox
        .entries
        .iter()
        .find(|entry| entry.record.invocation_id == id)
}

pub(super) fn wake_ready(local: &mut LocalState) {
    let ready: Vec<_> = local
        .actors
        .iter()
        .filter_map(|(address, inbox)| {
            let index = inbox.head()?;
            let child = inbox.entries[index].record.child.as_ref()?;
            let target = local.actors.get(&target(&inbox.origin, child))?;
            lookup(target, &child.invocation_id)?
                .record
                .status
                .is_terminal()
                .then(|| (address.clone(), index))
        })
        .collect();
    for (address, index) in ready {
        let parent = &mut local
            .actors
            .get_mut(&address)
            .expect("waiting parent")
            .entries[index];
        parent.record.child = None;
        parent.record.status = ActorStatus::Queued;
    }
}

pub(super) fn wait(
    local: &mut LocalState,
    corr_id: &str,
    origin: &str,
    address: &str,
    id: &str,
    token: &str,
    child: ActorAddress,
) -> String {
    let missing = || err(KIND, corr_id, 404, "invocation not found");
    let Some(parent) = local
        .actors
        .get(address)
        .and_then(|inbox| lookup(inbox, id))
    else {
        return missing();
    };
    if !parent.owns(token) {
        return err(KIND, corr_id, 409, "turn_lost");
    }
    let Some(entry) = local
        .actors
        .get(&target(origin, &child))
        .and_then(|inbox| lookup(inbox, &child.invocation_id))
    else {
        return missing();
    };
    let ready = entry.record.status.is_terminal();
    if !ready {
        // A queued child depends on the head of its own FIFO.
        let mut seen = HashSet::from([address.to_owned()]);
        let mut next = Some(&child);
        while let Some(dependency) = next {
            let key = target(origin, dependency);
            let inbox = local.actors.get(&key);
            if !seen.insert(key) {
                return err(KIND, corr_id, 409, "child_cycle");
            }
            next = inbox.and_then(|queue| queue.entries[queue.head()?].record.child.as_ref());
        }
    }
    let inbox = local.actors.get_mut(address).expect("retained parent");
    let index = inbox.head().expect("leased head");
    let parent = &mut inbox.entries[index];
    parent.record.child = (!ready).then_some(child);
    parent.record.status = if ready {
        ActorStatus::Queued
    } else {
        ActorStatus::Suspended
    };
    parent.lease = None;
    parent.resume_value = None;
    ok(KIND, corr_id, json!(parent.record))
}

pub(super) fn inspect(
    inbox: Option<&Inbox>,
    corr_id: &str,
    name: &str,
    key: &str,
    after: u32,
    limit: u32,
) -> String {
    let mut records = inbox
        .into_iter()
        .flat_map(|inbox| &inbox.entries)
        .filter(|entry| entry.record.sequence > after);
    let entries: Vec<_> = records
        .by_ref()
        .take(limit as usize)
        .map(|entry| {
            let record = &entry.record;
            ActorInspectionEntry {
                invocation_id: record.invocation_id.clone(),
                sequence: record.sequence,
                method: record.method.clone(),
                status: record.status,
                attempt: record.attempt,
                max_attempts: record.max_attempts,
                checkpoint_index: record.checkpoint_index,
                wait_id: record.wait_id.clone(),
                child: record.child.clone(),
                pending_instructions: entry.instructions.pending.len() as u32,
                lease_expirations: entry.lease_expirations,
            }
        })
        .collect();
    let mut page = json!({"status":"inspected","name":name,"key":key,"entries":entries});
    if records.next().is_some() {
        page["nextSequence"] = json!(entries.last().expect("positive limit").sequence);
    }
    ok(KIND, corr_id, page)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Instruction {
    sequence: u32,
    instruction_id: String,
    instruction: Value,
}

#[derive(Clone, Default, Serialize)]
pub(super) struct Steering {
    pending: VecDeque<Instruction>,
    fingerprints: HashMap<String, String>,
    acknowledged: u32,
}

impl Steering {
    pub fn unused(&self) -> bool {
        self.fingerprints.is_empty()
    }

    pub fn enqueue(
        &mut self,
        id: String,
        mut instruction: Value,
        terminal: bool,
    ) -> Result<(), &'static str> {
        instruction.headers = instruction.headers.filter(|headers| !headers.is_empty());
        let mut canonical = json!(instruction);
        canonical.sort_all_objects();
        let hash = format!("{:x}", Sha256::digest(canonical.to_string()));
        if let Some(previous) = self.fingerprints.get(&id) {
            return if *previous == hash {
                Ok(())
            } else {
                Err("instruction_conflict")
            };
        }
        if terminal {
            return Err("invocation_finished");
        }
        if self.pending.len() >= 100 {
            return Err("instruction_limit");
        }
        let sequence = self
            .acknowledged
            .checked_add(self.pending.len() as u32 + 1)
            .ok_or("sequence_exhausted")?;
        self.fingerprints.insert(id.clone(), hash);
        self.pending.push_back(Instruction {
            sequence,
            instruction_id: id,
            instruction,
        });
        Ok(())
    }

    pub fn read(&self, through: &mut u32) -> Json {
        *through = self
            .pending
            .back()
            .map_or(self.acknowledged, |item| item.sequence);
        json!(self.pending)
    }

    pub fn prefix(&self, through: Option<u32>, read: u32) -> Option<usize> {
        match through {
            None | Some(0) => Some(0),
            Some(sequence) if (self.acknowledged..=read).contains(&sequence) => {
                Some((sequence - self.acknowledged) as usize)
            }
            _ => None,
        }
    }

    pub fn unacknowledged(&self, prefix: usize) -> bool {
        prefix < self.pending.len()
    }

    pub fn acknowledge(&mut self, prefix: usize) {
        self.acknowledged += prefix as u32;
        self.pending.drain(..prefix);
    }
}
