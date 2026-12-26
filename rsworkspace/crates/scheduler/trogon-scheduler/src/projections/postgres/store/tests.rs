use sqlx::postgres::PgPoolOptions;
use trogon_std::env::InMemoryEnv;

use super::*;
use crate::PostgresUrl;

#[tokio::test]
async fn an_explicit_tls_disable_reaches_the_connection_attempt() {
    let url = PostgresUrl::parse(
        "postgres://postgres:postgres@127.0.0.1:1/postgres?sslmode=disable",
        &InMemoryEnv::new(),
    )
    .expect("an explicit TLS disable is valid");

    let Err(error) = PostgresSchedulesProjection::connect(
        &url,
        PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_millis(100)),
    )
    .await
    else {
        panic!("the discarded local port has no Postgres server");
    };

    let SchedulerError::Kv { context, source } = error else {
        panic!("a failed Postgres connection must remain a KV infrastructure error");
    };

    assert_eq!(context, "failed to connect to the schedules Postgres database");
    assert!(matches!(
        source.as_ref().downcast_ref::<sqlx::Error>(),
        Some(sqlx::Error::PoolTimedOut)
    ));
}

#[tokio::test(start_paused = true)]
async fn a_statement_that_is_never_answered_fails() {
    let error = within(
        POSTGRES_STATEMENT_TIMEOUT,
        "failed to read projected schedule",
        std::future::pending::<Result<(), sqlx::Error>>(),
    )
    .await
    .unwrap_err();

    assert_eq!(
        error.to_string(),
        "KV error: failed to read projected schedule: deadline has elapsed"
    );
}
