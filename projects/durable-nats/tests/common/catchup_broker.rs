use testcontainers::{
    core::{IntoContainerPort, Mount, WaitFor},
    ContainerAsync, GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

pub async fn broker() -> anyhow::Result<(Option<ContainerAsync<GenericImage>>, async_nats::Client)>
{
    let (container, address) = if let Ok(address) = std::env::var("DURABLE_CATCHUP_NATS_URL") {
        let parsed = url::Url::parse(&address)?;
        anyhow::ensure!(
            parsed.scheme() == "nats"
                && matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]"))
                && parsed.port().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && matches!(parsed.path(), "" | "/")
                && parsed.query().is_none()
                && parsed.fragment().is_none(),
            "catch-up regression requires an owned literal-loopback broker"
        );
        (None, address)
    } else {
        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_mount(Mount::bind_mount(
                    format!(
                        "{}/tests/fixtures/nats-catchup-capacity.conf",
                        env!("CARGO_MANIFEST_DIR")
                    ),
                    "/nats.conf",
                ))
                .with_cmd(["-c", "/nats.conf"])
        })
        .await?;
        let port = published_port(&container, 4222).await;
        (Some(container), format!("nats://127.0.0.1:{port}"))
    };
    let client = {
        let __nats_address = address;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    assert_eq!(client.server_info().max_payload, 32_768);
    eprintln!(
        "catch-up regression broker version {}",
        client.server_info().version
    );
    Ok((container, client))
}
