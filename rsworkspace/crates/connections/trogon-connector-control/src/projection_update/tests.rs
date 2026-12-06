use super::*;
use trogon_nats::test_support::JetStreamTestServer;

#[tokio::test]
async fn an_older_writer_cannot_regress_a_projection() {
    let server = JetStreamTestServer::start().await;
    let bucket = server
        .jetstream()
        .await
        .create_key_value(kv::Config {
            bucket: "PROJECTION_VERSION_TEST".to_owned(),
            ..Default::default()
        })
        .await
        .expect("bucket");
    project(&bucket, "release", &(2_u64, "current".to_owned()), |row| row.0)
        .await
        .expect("current");
    project(&bucket, "release", &(1_u64, "stale".to_owned()), |row| row.0)
        .await
        .expect("stale");
    let actual = bucket.get("release").await.expect("get").expect("projection");
    assert_eq!(
        serde_json::from_slice::<(u64, String)>(&actual).expect("decode"),
        (2, "current".into())
    );
}
