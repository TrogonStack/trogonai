use std::time::Duration;

use bollard::errors::Error;
use futures::stream;

use super::*;

#[tokio::test]
async fn a_stream_whose_headers_time_out_names_the_call_and_the_deadline() {
    let mut reply = stream::iter([Err::<(), _>(Error::RequestTimeoutError)]);

    let result = next_within_idle(&mut reply, "export_image", Duration::from_secs(1)).await;

    assert_eq!(
        result.map_err(|error| error.to_string()).map(|item| item.is_some()),
        Err("export_image sent no data for 1s".to_string())
    );
}
