use super::*;
use crate::test_support::Server;

#[tokio::test]
async fn deployed_duplicate_projection_restores_the_link_at_its_cursor() -> Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    store
        .snapshots
        .put(
            DuplicateProjection::KEY,
            include_bytes!("../projection/fixtures/tenant.issue_duplicates.v2.json")
                .as_slice()
                .into(),
        )
        .await?;
    assert!(store.issue_projection::<DuplicateProjection>(0).await?.links.is_empty());
    let state = store.issue_projection::<DuplicateProjection>(1).await?;
    assert_eq!(
        state.links,
        BTreeMap::from([(
            "brd-01jd0000000000000000000050/thr-01jd0000000000000000000050".to_owned(),
            "brd-01jd0000000000000000000050/thr-01jd0000000000000000000051".to_owned(),
        )])
    );
    assert!(state.aliases.is_empty());
    Ok(())
}
