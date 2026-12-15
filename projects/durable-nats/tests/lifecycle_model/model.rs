//! Lifecycle model v1. One instance is one logical origin.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MODEL_VERSION: u32 = 1;

type Tags = BTreeMap<String, String>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub headers: Option<Tags>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Resolved,
    Rejected,
    RejectedCanceled,
    RejectedTimedout,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Promise {
    pub id: String,
    pub state: State,
    pub param: Payload,
    pub value: Payload,
    #[serde(default)]
    pub tags: Tags,
    pub timeout_at: i64,
    pub created_at: i64,
    pub settled_at: Option<i64>,
    pub settlement_seq: Option<u64>,
}

impl Promise {
    fn target(&self) -> Option<&String> {
        self.tags.get("workflow:target").filter(|v| !v.is_empty())
    }

    fn timer(&self) -> bool {
        self.tags.get("workflow:timer").is_some_and(|v| v == "true")
    }

    fn external(&self) -> bool {
        self.target().is_some()
            || self.timer()
            || self
                .tags
                .get("workflow:external")
                .is_some_and(|v| v == "true")
            || self
                .tags
                .get("workflow:scope")
                .is_some_and(|v| v == "global")
    }
}

/// Both maps describe a complete origin within one retention interval.
pub fn retained(
    before: &BTreeMap<String, Promise>,
    after: &BTreeMap<String, Promise>,
) -> Result<(), String> {
    for (id, old) in before {
        let new = after
            .get(id)
            .ok_or_else(|| format!("retained promise disappeared: {id}"))?;
        if old.state != State::Pending && new != old {
            return Err(format!("retained settlement changed: {id}"));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Pending,
    Acquired,
    Suspended,
    Halted,
    Fulfilled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub state: Phase,
    #[serde(default)]
    pub version: i32,
    pub pid: Option<String>,
    pub ttl: Option<i64>,
    pub attempt: Option<u64>,
    #[serde(default)]
    pub resumes: Vec<String>,
}

#[derive(Clone, Debug)]
struct Work {
    task: Task,
    alarm: Option<i64>,
    next_attempt: bool,
}

impl Work {
    fn move_to(&mut self, phase: Phase) {
        self.task.state = phase;
        self.task.pid = None;
        self.task.ttl = None;
        self.alarm = None;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Unblock {
        address: String,
        promise: Box<Promise>,
    },
    Execute {
        address: String,
        id: String,
        version: i32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub action_status: Option<u16>,
    pub promise: Option<Promise>,
    pub task: Option<Task>,
}

impl Reply {
    fn status(status: u16) -> Self {
        Self {
            status,
            action_status: None,
            promise: None,
            task: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Create {
    pub id: String,
    pub timeout_at: i64,
    #[serde(default)]
    pub param: Payload,
    #[serde(default)]
    pub tags: Tags,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Settlement {
    pub id: String,
    pub state: State,
    #[serde(default)]
    pub value: Payload,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Worker {
    pub pid: String,
    pub ttl: i64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Fence {
    pub id: String,
    pub version: i32,
}

#[derive(Clone, Debug)]
pub enum Operation {
    Create(Create),
    Get(String),
    Settle(Settlement),
    Listen {
        awaited: String,
        address: String,
    },
    Callback {
        awaited: String,
        awaiter: String,
    },
    PromiseWake {
        id: String,
        deadline: i64,
    },
    Start(Create, Worker),
    TaskGet(String),
    Acquire(Fence, Worker),
    Heartbeat {
        pid: String,
        tasks: Vec<Fence>,
    },
    Release(Fence),
    Suspend(Fence, Vec<String>),
    Halt(String),
    Continue(String),
    Fulfill(Fence, Settlement),
    FencedCreate(Fence, Create),
    FencedSettle(Fence, Settlement),
    TaskWake {
        fence: Fence,
        lease: bool,
        deadline: i64,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Origin {
    pub promises: BTreeMap<String, Promise>,
    sequence: u64,
    work: BTreeMap<String, Work>,
    listeners: BTreeMap<String, BTreeSet<String>>,
    callbacks: BTreeMap<String, BTreeSet<String>>,
    pub obligations: Vec<Effect>,
    pub rearmed: bool,
    delivered: Vec<Effect>,
}

const RETRY_MS: i64 = 5_000;

impl Origin {
    pub fn task(&self, id: &str) -> Option<&Task> {
        self.work.get(id).map(|w| &w.task)
    }

    pub fn alarm(&self, id: &str) -> Option<i64> {
        self.work.get(id)?.alarm
    }

    pub fn observe(&mut self, effect: &Effect) -> bool {
        if let Some(index) = self.obligations.iter().position(|e| e == effect) {
            self.delivered.push(self.obligations.remove(index));
            true
        } else {
            self.delivered.contains(effect)
        }
    }

    fn offer(&mut self, id: &str, now: i64) {
        let work = self.work.get_mut(id).unwrap();
        work.move_to(Phase::Pending);
        work.alarm = Some(now + RETRY_MS);
        let effect = Effect::Execute {
            address: self.promises[id].target().unwrap().clone(),
            id: id.to_owned(),
            version: work.task.version,
        };
        if !self.obligations.contains(&effect) {
            self.obligations.push(effect);
        }
    }

    fn resume(&mut self, awaiter: &str, awaited: &str, now: i64) {
        let task = &mut self.work.get_mut(awaiter).unwrap().task;
        match task.state {
            Phase::Fulfilled => (),
            Phase::Suspended => {
                task.resumes = vec![awaited.to_owned()];
                self.offer(awaiter, now);
            }
            _ if !task.resumes.iter().any(|id| id == awaited) => {
                task.resumes.push(awaited.to_owned())
            }
            _ => (),
        }
    }

    fn settle(&mut self, id: &str, state: State, value: Payload, at: i64, now: i64) {
        let p = self.promises.get_mut(id).unwrap();
        if p.state != State::Pending {
            return;
        }
        self.sequence = self.sequence.checked_add(1).expect("model sequence bound");
        p.state = state;
        p.value = value;
        p.settled_at = Some(at);
        p.settlement_seq = Some(self.sequence);
        if let Some(w) = self.work.get_mut(id) {
            w.move_to(Phase::Fulfilled);
            w.task.resumes.clear();
        }
        for address in self.listeners.remove(id).unwrap_or_default() {
            self.obligations.push(Effect::Unblock {
                address,
                promise: Box::new(p.clone()),
            });
        }
        for waiting in self.callbacks.values_mut() {
            waiting.remove(id);
        }
        for awaiter in self.callbacks.remove(id).unwrap_or_default() {
            self.resume(&awaiter, id, now);
        }
    }

    fn expire(&mut self, now: i64) {
        let mut due: Vec<_> = self
            .promises
            .values()
            .filter(|p| p.state == State::Pending && p.timeout_at <= now)
            .map(|p| (p.timeout_at, p.id.clone()))
            .collect();
        due.sort();
        for (deadline, id) in due {
            let state = if self.promises[&id].timer() {
                State::Resolved
            } else {
                State::RejectedTimedout
            };
            self.settle(&id, state, Payload::default(), deadline, now);
        }
    }

    fn promise_reply(&self, id: &str) -> Reply {
        match self.promises.get(id) {
            Some(p) => Reply {
                promise: Some(p.clone()),
                ..Reply::status(200)
            },
            None => Reply::status(404),
        }
    }

    fn acquire(&mut self, id: &str, worker: &Worker, now: i64) -> Reply {
        let w = self.work.get_mut(id).unwrap();
        w.task.state = Phase::Acquired;
        w.task.pid = Some(worker.pid.clone());
        w.task.ttl = Some(worker.ttl);
        w.alarm = Some(now + worker.ttl);
        w.task.version += 1;
        w.task.resumes.clear();
        if w.next_attempt {
            w.task.attempt = Some(w.task.attempt.unwrap_or(0) + 1);
            w.next_attempt = false;
        }
        Reply {
            task: self.task(id).cloned(),
            ..self.promise_reply(id)
        }
    }

    fn create(&mut self, input: &Create, worker: Option<&Worker>, now: i64) -> Reply {
        let id = &input.id;
        let promise = Promise {
            id: id.clone(),
            state: State::Pending,
            param: input.param.clone(),
            value: Payload::default(),
            tags: input.tags.clone(),
            timeout_at: input.timeout_at,
            created_at: now.min(input.timeout_at),
            settled_at: None,
            settlement_seq: None,
        };
        let targeted = promise.target().is_some();
        if (targeted && promise.timer()) || (!targeted && worker.is_some()) {
            return Reply::status(400);
        }
        if !self.promises.contains_key(id) {
            self.promises.insert(id.clone(), promise);
            if targeted {
                self.work.insert(
                    id.clone(),
                    Work {
                        task: Task {
                            id: id.clone(),
                            state: Phase::Pending,
                            version: 0,
                            pid: None,
                            ttl: None,
                            attempt: None,
                            resumes: vec![],
                        },
                        alarm: None,
                        next_attempt: true,
                    },
                );
                if worker.is_none() && now < input.timeout_at {
                    if let Some(delay) = input
                        .tags
                        .get("workflow:delay")
                        .and_then(|s| s.parse().ok())
                        .filter(|d| *d > now)
                    {
                        self.work.get_mut(id).unwrap().alarm = Some(delay);
                    } else {
                        self.offer(id, now);
                    }
                }
            }
            self.expire(now);
        }
        let Some(worker) = worker else {
            return self.promise_reply(id);
        };
        match self.task(id).map(|t| t.state) {
            None => Reply::status(422),
            Some(Phase::Pending) => self.acquire(id, worker, now),
            Some(Phase::Fulfilled) => Reply {
                task: self.task(id).cloned(),
                ..self.promise_reply(id)
            },
            _ => Reply::status(409),
        }
    }

    pub fn step(&mut self, op: &Operation, now: i64) -> Option<Reply> {
        let before = self.promises.clone();
        self.rearmed = false;
        self.expire(now);
        let reply = self.dispatch(op, now);
        retained(&before, &self.promises).expect("model broke retention");
        reply
    }

    fn dispatch(&mut self, op: &Operation, now: i64) -> Option<Reply> {
        use Operation::*;
        let status = |code| Some(Reply::status(code));
        Some(match op {
            Create(input) => self.create(input, None, now),
            Start(input, worker) => self.create(input, Some(worker), now),
            Get(id) => self.promise_reply(id),
            Settle(s) if matches!(s.state, State::Pending | State::RejectedTimedout) => {
                return status(400)
            }
            Settle(s) => {
                if self.promises.contains_key(&s.id) {
                    self.settle(&s.id, s.state, s.value.clone(), now, now);
                }
                self.promise_reply(&s.id)
            }
            Listen { awaited, .. } | Callback { awaited, .. } => {
                let Some(p) = self.promises.get(awaited) else {
                    return status(404);
                };
                if !p.external() {
                    return status(422);
                }
                match op {
                    Listen { address, .. } if p.state == State::Pending => {
                        self.listeners
                            .entry(awaited.clone())
                            .or_default()
                            .insert(address.clone());
                    }
                    Callback { awaiter, .. } => {
                        let Some(task) = self.task(awaiter) else {
                            return status(422);
                        };
                        if p.state != State::Pending {
                            self.resume(awaiter, awaited, now);
                        } else if task.state != Phase::Fulfilled {
                            self.callbacks
                                .entry(awaited.clone())
                                .or_default()
                                .insert(awaiter.clone());
                        }
                    }
                    _ => (),
                }
                self.promise_reply(awaited)
            }
            // The pending promise itself is the armed deadline. Early or obsolete
            // deliveries leave it intact. Due promises already expired on entry.
            PromiseWake { id, deadline } => {
                self.rearmed = self
                    .promises
                    .get(id)
                    .is_some_and(|p| p.state == State::Pending && p.timeout_at == *deadline);
                return None;
            }
            TaskGet(id) => match self.task(id) {
                Some(t) => Reply {
                    task: Some(t.clone()),
                    ..Reply::status(200)
                },
                None => Reply::status(404),
            },
            Acquire(f, worker) => {
                let Some(t) = self.task(&f.id) else {
                    return status(404);
                };
                if t.version != f.version || t.state != Phase::Pending {
                    return status(409);
                }
                self.acquire(&f.id, worker, now)
            }
            Heartbeat { pid, tasks } => {
                for f in tasks {
                    if let Some(w) = self.work.get_mut(&f.id) {
                        if w.task.state == Phase::Acquired
                            && w.task.version == f.version
                            && w.task.pid.as_ref() == Some(pid)
                        {
                            w.alarm = Some(now + w.task.ttl.unwrap());
                        }
                    }
                }
                Reply::status(200)
            }
            TaskWake {
                fence: f,
                lease,
                deadline,
            } => {
                let w = self.work.get_mut(&f.id)?;
                let phase = if *lease {
                    Phase::Acquired
                } else {
                    Phase::Pending
                };
                if w.task.state == phase
                    && w.task.version == f.version
                    && w.alarm == Some(*deadline)
                {
                    if now < *deadline {
                        self.rearmed = true;
                        return None;
                    }
                    w.next_attempt |= *lease;
                    self.offer(&f.id, now);
                }
                return None;
            }
            Halt(id) | Continue(id) => {
                let Some(w) = self.work.get_mut(id) else {
                    return status(404);
                };
                if w.task.state == Phase::Fulfilled {
                    return status(409);
                }
                if matches!(op, Halt(_)) {
                    w.move_to(Phase::Halted);
                } else if w.task.state == Phase::Halted {
                    self.offer(id, now);
                } else {
                    return status(409);
                }
                Reply::status(200)
            }
            Release(f)
            | Fulfill(f, _)
            | Suspend(f, _)
            | FencedCreate(f, _)
            | FencedSettle(f, _) => {
                let id = &f.id;
                let Some(w) = self.work.get_mut(id) else {
                    return status(404);
                };
                if w.task.state != Phase::Acquired || w.task.version != f.version {
                    return status(409);
                }
                match op {
                    FencedCreate(_, c) => {
                        let inner = self.create(c, None, now);
                        Reply {
                            action_status: Some(inner.status),
                            promise: inner.promise,
                            ..Reply::status(200)
                        }
                    }
                    FencedSettle(_, s) => {
                        let inner = self.dispatch(&Settle(s.clone()), now).unwrap();
                        Reply {
                            action_status: Some(inner.status),
                            promise: inner.promise,
                            ..Reply::status(200)
                        }
                    }
                    Fulfill(_, s) => {
                        if &s.id != id
                            || matches!(s.state, State::Pending | State::RejectedTimedout)
                        {
                            return status(400);
                        }
                        self.settle(id, s.state, s.value.clone(), now, now);
                        self.promise_reply(id)
                    }
                    Suspend(_, ids) => {
                        if ids.is_empty()
                            || ids.contains(id)
                            || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
                        {
                            return status(400);
                        }
                        if ids
                            .iter()
                            .any(|i| !self.promises.get(i).is_some_and(Promise::external))
                        {
                            return status(422);
                        }
                        w.task.resumes.clear();
                        if ids.iter().any(|i| self.promises[i].state != State::Pending) {
                            return status(300);
                        }
                        w.move_to(Phase::Suspended);
                        for i in ids {
                            self.callbacks
                                .entry(i.clone())
                                .or_default()
                                .insert(id.clone());
                        }
                        Reply::status(200)
                    }
                    Release(_) => {
                        w.next_attempt = true;
                        self.offer(id, now);
                        Reply::status(200)
                    }
                    _ => unreachable!(),
                }
            }
        })
    }
}
