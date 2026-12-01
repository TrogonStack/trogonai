use super::*;

#[test]
fn one_slot_spans_allocation_registration_and_rollback() -> anyhow::Result<()> {
    let slots = LeaseSlots::with_limit(1);
    let a = LeaseId::new("a");
    let b = LeaseId::new("b");
    let mut active = HashMap::new();
    let pending = slots.reserve(&a, &active)?;
    assert!(slots.reserve(&b, &active).is_err());
    active.insert(a.to_string(), ());
    assert_eq!(slots.state().occupied(&active), 1);
    drop(pending);
    assert!(slots.reserve(&b, &active).is_err());

    let replacement = slots.reserve(&a, &active)?;
    active.remove(a.as_str());
    assert!(slots.reserve(&b, &active).is_err());
    drop(replacement);
    assert_eq!(slots.state().occupied(&active), 0);
    let _next = slots.reserve(&b, &active)?;
    Ok(())
}
