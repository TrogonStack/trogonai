use std::num::NonZeroU64;

use super::{Materialization, RootOwner};

#[test]
fn a_deletion_fence_prevents_materializing_the_earlier_batch() {
    let batch = NonZeroU64::new(1).unwrap();
    let issue = NonZeroU64::new(2).unwrap();
    assert_eq!(Materialization::Vacant.winner(issue, batch), Some(RootOwner::Batch));
    assert_eq!(Materialization::Fenced.winner(issue, batch), None);
}
