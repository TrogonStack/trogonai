use std::error::Error as _;

use super::*;

#[test]
fn recovery_keeps_the_worker_error_as_its_source() {
    let error = ServeError::from(K8sWorkerError::LeaseAlreadyHeld);

    let source = error.source().map(ToString::to_string);

    assert_eq!(source, Some(K8sWorkerError::LeaseAlreadyHeld.to_string()));
}
