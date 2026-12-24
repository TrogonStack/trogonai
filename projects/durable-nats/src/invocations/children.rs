use super::{conflict, response, Inbox, Invocation, OriginState, KIND};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Address {
    pub name: String,
    pub key: String,
    pub invocation_id: String,
}

impl Address {
    fn lookup<'a>(&self, origin: &'a mut OriginState, now: i64) -> Option<&'a mut Invocation> {
        let inbox = origin
            .actor_inboxes
            .get_mut(&self.name)?
            .get_mut(&self.key)?;
        inbox.expire(now);
        inbox.records.get_mut(&self.invocation_id)
    }

    fn creates_cycle(&self, origin: &OriginState, parent: &Address) -> bool {
        // An invocation behind a suspended head depends on that head too.
        let mut seen = HashSet::new();
        let mut cursor = self;
        loop {
            if (cursor.name == parent.name && cursor.key == parent.key)
                || !seen.insert((&cursor.name, &cursor.key))
            {
                return true;
            }
            let Some(child) = origin
                .actor_inboxes
                .get(&cursor.name)
                .and_then(|keys| keys.get(&cursor.key))
                .and_then(Inbox::head)
                .and_then(|head| head.child.as_ref())
            else {
                return false;
            };
            cursor = child;
        }
    }
}

pub(super) fn wait(
    origin: &mut OriginState,
    corr_id: &str,
    now: i64,
    parent: Address,
    turn_token: &str,
    child: Address,
) -> Vec<u8> {
    let missing = || response(KIND, corr_id, 404, "invocation not found");
    let Some(owner) = parent.lookup(origin, now) else {
        return missing();
    };
    if !owner.owns(turn_token) {
        return conflict(corr_id, "turn_lost");
    }
    let Some(target) = child.lookup(origin, now) else {
        return missing();
    };
    let ready = target.terminal();
    if !ready && child.creates_cycle(origin, &parent) {
        return conflict(corr_id, "child_cycle");
    }

    // The child can finish between the worker's last read and registration.
    // Requeue the same attempt in that case, without waiting for another event.
    let owner = parent.lookup(origin, now).expect("retained parent");
    owner.release(if ready { "pending" } else { "suspended" });
    owner.resume_value = None;
    owner.child = (!ready).then_some(child);
    owner.reply(corr_id, &parent.name, &parent.key, false, None)
}

impl Inbox {
    fn wake(&mut self) {
        let id = self.pending.front().expect("suspended head");
        let head = self.records.get_mut(id).expect("retained head");
        head.child = None;
        head.release("pending");
    }
}

pub(super) fn settled(origin: &mut OriginState, name: &str, key: &str, id: &str) {
    for inbox in origin
        .actor_inboxes
        .values_mut()
        .flat_map(|keys| keys.values_mut())
    {
        if inbox
            .head()
            .and_then(|head| head.child.as_ref())
            .is_some_and(|child| {
                child.name == name && child.key == key && child.invocation_id == id
            })
        {
            inbox.wake();
        }
    }
}

// A child's final lease may expire without a child worker or another request
// on its key. Project that expiry before observing or claiming the parent.
pub(super) fn refresh(origin: &mut OriginState, name: &str, key: Option<&str>, now: i64) {
    let Some(keys) = origin.actor_inboxes.get(name) else {
        return;
    };
    let waiting = |(key, inbox): (&String, &Inbox)| {
        let child = inbox.head()?.child.as_ref()?;
        Some((key.clone(), child.clone()))
    };
    let waits: Vec<_> = match key {
        Some(key) => keys
            .get_key_value(key)
            .and_then(waiting)
            .into_iter()
            .collect(),
        None => keys.iter().filter_map(waiting).collect(),
    };
    for (key, child) in waits {
        if child
            .lookup(origin, now)
            .is_some_and(|target| target.terminal())
        {
            origin
                .actor_inboxes
                .get_mut(name)
                .and_then(|keys| keys.get_mut(&key))
                .expect("retained parent")
                .wake();
        }
    }
}
