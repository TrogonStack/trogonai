use super::*;
use trogon_decider_runtime::{PrincipalId, PrincipalKind};

#[test]
fn principal_kind_and_subject_id_select_the_namespace() {
    let service = CommandPrincipal::new(PrincipalKind::Service, PrincipalId::new("office").unwrap());
    let person = CommandPrincipal::new(PrincipalKind::Person, service.id().clone());
    let owner = ScheduleOwner::from_principal(&service);
    let id = owner.schedule_id(42);
    assert_eq!(id.to_string(), "schedule_c64426e3-d61c-3925-0000-00000000002a");
    assert_eq!(id.storage_key(), "c64426e3d61c3925000000000000002a");
    assert!(owner.owns(&id));
    assert!(owner.owns_key(&id.storage_key()));
    assert!(!owner.owns_key(&id.as_uuid().hyphenated().to_string()));
    assert!(!owner.owns_key(&id.to_string()));
    assert!(!owner.owns_key(&format!("{}0", id.storage_key())));
    assert!(owner.owns(&owner.schedule_id(u64::MAX)));
    assert!(!ScheduleOwner::from_principal(&person).owns(&id));
}
