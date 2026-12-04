use super::{Entry, State};

#[test]
fn existing_watcher_journal_payloads_replay_without_changing_serialized_fields() -> anyhow::Result<()> {
    let records = [
        r#"{"Scanned":{"through":12,"matches":[{"id":"legacy","source":{"position":11,"watcher":"review","thread":"thread"},"attempts":0,"lease":null,"retry_at_ms":null}]}}"#,
        r#"{"Changed":[{"Set":{"id":"legacy","source":{"position":11,"watcher":"review","thread":"thread"},"attempts":1,"lease":{"key":"legacy-lease","until_ms":300000},"retry_at_ms":null}}]}"#,
        r#"{"WakeReserved":{"next_ms":5000}}"#,
    ];
    let mut state = State::default();
    for record in records {
        let entry: Entry = serde_json::from_str(record)?;
        assert_eq!(serde_json::to_string(&entry)?, record);
        state.apply(entry);
    }
    assert_eq!(state.after, 12);
    assert_eq!(state.wake_after_ms, 5000);
    let item = state.pending.get("legacy").unwrap();
    assert_eq!(item.source.position, 11);
    assert_eq!(item.attempts, 1);
    assert_eq!(item.lease.as_ref().unwrap().key, "legacy-lease");
    state.apply(serde_json::from_str(r#"{"Changed":[{"Remove":"legacy"}]}"#)?);
    assert!(state.pending.is_empty());
    Ok(())
}
