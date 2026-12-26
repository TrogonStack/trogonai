use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, Thread};

use trogon_sandbox_wasmkernel_protocol::RequestId;

use crate::request_error::RequestError;
use crate::switch::Switch;

/// The requests that have not ended, each on a thread of its own.
#[derive(Clone)]
pub(crate) struct InFlight {
    requests: Arc<Mutex<BTreeMap<RequestId, Driver>>>,
    max: usize,
}

struct Driver {
    kill: Arc<Switch>,
    thread: Thread,
}

impl InFlight {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            requests: Arc::default(),
            max,
        }
    }

    /// Runs `work` on a new thread, then hands what it returns to `reply`. The id is free again before `reply` runs,
    /// so the worker can use it as soon as it reads the answer.
    pub(crate) fn start<T>(
        &self,
        id: RequestId,
        work: impl FnOnce(&Switch) -> T + Send + 'static,
        reply: impl FnOnce(T) + Send + 'static,
    ) -> Result<(), RequestError> {
        let mut requests = self.requests();
        if requests.contains_key(&id) {
            return Err(RequestError::DuplicateId);
        }
        if requests.len() >= self.max {
            return Err(RequestError::LimitReached("running-per-sandbox"));
        }
        let kill = Arc::new(Switch::default());
        let (table, switch) = (self.clone(), kill.clone());
        let started: io::Result<_> = thread::Builder::new().name("request".into()).spawn(move || {
            let done = work(&switch);
            table.requests().remove(&id);
            reply(done);
        });
        let thread = started?.thread().clone();
        requests.insert(id, Driver { kill, thread });
        Ok(())
    }

    pub(crate) fn kill(&self, id: RequestId) {
        if let Some(driver) = self.requests().get(&id) {
            driver.kill.turn(&driver.thread);
        }
    }

    fn requests(&self) -> MutexGuard<'_, BTreeMap<RequestId, Driver>> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
