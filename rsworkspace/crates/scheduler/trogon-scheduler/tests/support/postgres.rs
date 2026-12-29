use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::core::Mount;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use trogon_nats::test_support::{published_port, start_tied};
use trogon_std::env::InMemoryEnv;

use super::{PostgresSchedulesProjection, PostgresUrl};

pub async fn start_server() -> (ContainerAsync<Postgres>, String) {
    // These disposable projection tests do not exercise crash durability. Keep
    // initdb fsync independent of the shared container daemon's disk contention.
    let container = start_tied(|| {
        Postgres::default()
            .with_mount(Mount::tmpfs_mount("/var/lib/postgresql/data").with_size_bytes(256 * 1024 * 1024))
    })
    .await
    .expect("start postgres container");
    let address = address(&container).await;
    (container, address)
}

pub async fn address(container: &ContainerAsync<Postgres>) -> String {
    let host = container.get_host().await.expect("container host");
    let port = published_port(container, 5432).await;
    format!("postgres://postgres:postgres@{host}:{port}/postgres")
}

pub async fn start() -> (ContainerAsync<Postgres>, PostgresSchedulesProjection) {
    let (container, address) = start_server().await;
    let url =
        PostgresUrl::parse(&format!("{address}?sslmode=disable"), &InMemoryEnv::new()).expect("test container URL");
    let store = PostgresSchedulesProjection::connect(&url, sqlx::postgres::PgPoolOptions::new().max_connections(5))
        .await
        .expect("connect and run migrations");
    (container, store)
}
