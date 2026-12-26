#![allow(clippy::unwrap_used)]

use trogon_std::env::InMemoryEnv;

use super::*;

const URL: &str = "postgres://scheduler:hunter2@db.internal/schedules";

fn select(settings: &[(&str, &str)]) -> Result<Selection> {
    let env = InMemoryEnv::new();
    for (name, value) in settings {
        env.set(*name, *value);
    }
    Selection::from_env(&env)
}

#[test]
fn reads_from_the_kv_bucket_unless_postgres_is_selected() {
    assert!(matches!(select(&[]).unwrap(), Selection::NatsKv));
    assert!(matches!(select(&[(ENV_POSTGRES_URL, URL)]).unwrap(), Selection::NatsKv));
    assert!(matches!(
        select(&[(ENV_READ_MODEL, "nats-kv")]).unwrap(),
        Selection::NatsKv
    ));
    assert!(matches!(
        select(&[(ENV_READ_MODEL, "postgres"), (ENV_POSTGRES_URL, URL)]).unwrap(),
        Selection::Postgres(_)
    ));
}

#[test]
fn refuses_any_other_read_model() {
    for value in ["", "Postgres", "postgres ", "kv"] {
        let error = select(&[(ENV_READ_MODEL, value), (ENV_POSTGRES_URL, URL)]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "TROGON_SCHEDULER_READ_MODEL must be nats-kv or postgres"
        );
    }
}

#[test]
fn postgres_requires_a_url_that_verifies_the_server() {
    let missing = select(&[(ENV_READ_MODEL, "postgres")]).unwrap_err();
    assert_eq!(
        missing.to_string(),
        "TROGON_SCHEDULER_READ_MODEL=postgres requires TROGON_SCHEDULER_POSTGRES_URL"
    );

    for url in [
        "",
        "mysql://scheduler:hunter2@db.internal/schedules",
        "postgres://scheduler:hunter2@db.internal:port/schedules",
        "postgres://scheduler:hunter2@db.internal/schedules?sslmode=require",
        "postgres://scheduler:hunter2@db.internal/schedules?sslmode=none",
    ] {
        let error = select(&[(ENV_READ_MODEL, "postgres"), (ENV_POSTGRES_URL, url)]).unwrap_err();
        let chain = format!("{error:?}");
        assert!(chain.starts_with("invalid TROGON_SCHEDULER_POSTGRES_URL"), "{chain}");
        assert!(!chain.contains("hunter2"), "{chain}");
    }
}
