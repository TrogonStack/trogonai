use super::*;
use crate::fixtures::{runtime_service, tenant};

#[test]
fn builds_the_caller_scoped_prefix_broker_grants_admit() {
    let tenant = tenant();
    let service = runtime_service();
    let prefix = session_lease_inbox_prefix(&tenant, &service).unwrap();
    assert_eq!(prefix.as_str(), format!("_INBOX.{tenant}.{service}.session-lease"));
}
