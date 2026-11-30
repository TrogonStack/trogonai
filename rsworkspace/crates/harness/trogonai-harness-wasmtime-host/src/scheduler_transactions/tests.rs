//! Unit tests.

use super::*;
use wit::HostTransactionWithStore;
struct Indeterminate {
    value: Option<Vec<u8>>,
}
impl TransactionBackend for Indeterminate {
    fn load(&mut self, _: wit::RecordKind) -> StorageFuture<'_, Result<Option<DurableRecord>, TransactionError>> {
        Box::pin(async {
            Ok(self.value.clone().map(|value| DurableRecord {
                session_id: "root".into(),
                value,
            }))
        })
    }
    fn save(&mut self, _: wit::RecordKind, value: Vec<u8>) -> StorageFuture<'_, Result<(), TransactionError>> {
        Box::pin(async move {
            self.value = Some(value);
            Err(TransactionError::CommitIndeterminate)
        })
    }
}
#[tokio::test]
async fn binding_preserves_indeterminate_and_allows_reload_on_same_resource() -> anyhow::Result<()> {
    let mut state = HostState::with_in_memory_stores(crate::HostStores::in_memory());
    let tx: Transaction = Arc::new(Mutex::new(Box::new(Indeterminate { value: None })));
    let rep = state.table.push(tx)?.rep();
    let mut store = wasmtime::Store::new(&crate::engine()?, state);
    store
        .run_concurrent(async |a| {
            assert!(matches!(
                Data::save(a, Resource::new_borrow(rep), wit::RecordKind::Control, vec![1]).await,
                Err(TransactionError::CommitIndeterminate)
            ));
            assert_eq!(
                Data::load(a, Resource::new_borrow(rep), wit::RecordKind::Control)
                    .await
                    .unwrap()
                    .unwrap()
                    .value,
                vec![1]
            );
        })
        .await?;
    Ok(())
}
