use super::*;

fn key(request_id: &str) -> PendingRoleKey {
    PendingRoleKey {
        project_id: "project".into(),
        team_id: "team".into(),
        sender_peer_id: "sender".into(),
        request_id: request_id.into(),
    }
}

fn numbered(count: usize) -> Vec<PendingRoleKey> {
    (0..count).map(|index| key(&format!("{index:04}"))).collect()
}

fn ids(keys: &[PendingRoleKey]) -> Vec<&str> {
    keys.iter().map(|key| key.request_id.as_str()).collect()
}

#[test]
fn fairness_visits_every_key_across_4096_entries() {
    let keys = numbered(4_096);
    let mut scheduler = PendingRoleScheduler::default();
    let mut seen = HashSet::new();
    let rounds = 4_096 / MESSAGE_LIMIT;
    for _ in 0..rounds {
        let batch = scheduler.select(&keys);
        assert_eq!(batch.len(), MESSAGE_LIMIT);
        for selected in batch {
            assert!(seen.insert(selected), "duplicate before a full cycle");
        }
    }
    assert_eq!(seen.len(), keys.len());
    let wrap = scheduler.select(&keys);
    assert_eq!(ids(&wrap), ids(&keys[..MESSAGE_LIMIT]));
}

#[test]
fn insertions_and_removals_keep_key_stable_rotation() {
    let mut keys = numbered(32);
    let mut scheduler = PendingRoleScheduler::default();
    let first = scheduler.select(&keys);
    assert_eq!(ids(&first), ids(&keys[..MESSAGE_LIMIT]));

    // Early inserts must not pull the cursor back and starve later keys.
    keys.insert(1, key("0000a"));
    let second = scheduler.select(&keys);
    assert_eq!(second[0].request_id, "0016");
    assert!(!second.iter().any(|item| item.request_id == "0000a"));

    let mut keys = numbered(32);
    let mut scheduler = PendingRoleScheduler::default();
    assert_eq!(scheduler.select(&keys)[MESSAGE_LIMIT - 1].request_id, "0015");
    // Removing the cursor key still advances among survivors after it.
    keys.retain(|item| item.request_id != "0015" && item.request_id != "0016");
    let resumed = scheduler.select(&keys);
    assert_eq!(resumed[0].request_id, "0017");
    assert!(!resumed.iter().any(|item| item.request_id == "0015"));
}

#[test]
fn terminal_keys_are_skipped_before_the_work_bound_and_wrap() {
    let mut keys = numbered(20);
    let mut scheduler = PendingRoleScheduler::default();
    for terminal in &keys[..18] {
        scheduler.remember_terminal(terminal);
    }
    let first = scheduler.select(&keys);
    assert_eq!(ids(&first), ["0018", "0019"]);
    assert_eq!(ids(&scheduler.select(&keys)), ["0018", "0019"]);

    keys.push(key("0020"));
    assert_eq!(ids(&scheduler.select(&keys)), ["0020", "0018", "0019"]);
}

#[test]
fn disappearing_terminal_hints_are_pruned() {
    let mut keys = numbered(3);
    let mut scheduler = PendingRoleScheduler::default();
    scheduler.remember_terminal(&keys[0]);
    scheduler.remember_terminal(&keys[1]);
    keys.remove(0);
    let selected = scheduler.select(&keys);
    assert_eq!(ids(&selected), ["0002"]);
    assert_eq!(scheduler.terminal.len(), 1);
    assert!(scheduler.terminal.contains(&key("0001")));
    assert!(!scheduler.terminal.contains(&key("0000")));
}

#[test]
fn a_terminal_key_does_not_hide_the_same_request_from_another_sender_or_team() {
    let closed = key("same-id");
    let sender = PendingRoleKey {
        sender_peer_id: "other".into(),
        ..closed.clone()
    };
    let team = PendingRoleKey {
        team_id: "other".into(),
        ..closed.clone()
    };
    let mut keys = vec![closed.clone(), sender.clone(), team.clone()];
    keys.sort();
    let mut scheduler = PendingRoleScheduler::default();
    scheduler.remember_terminal(&closed);
    let batch = scheduler.select(&keys);
    assert_eq!(batch.len(), 2);
    assert!(batch.contains(&sender));
    assert!(batch.contains(&team));
    assert!(scheduler.select(&[]).is_empty());
    assert!(scheduler.select(std::slice::from_ref(&closed)) == [closed]);
}
