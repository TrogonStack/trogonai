use std::io;

use bytes::{Bytes, BytesMut};
use futures::{Stream, StreamExt as _, stream};

/// Retains enough response bytes to catch a credential split across network chunks.
pub(super) fn without_credentials<E>(
    input: impl Stream<Item = Result<Bytes, E>>,
    secrets: Vec<Vec<u8>>,
) -> impl Stream<Item = Result<Bytes, io::Error>> {
    let retained = secrets.iter().map(Vec::len).max().unwrap_or(1) - 1;
    stream::try_unfold(
        (Box::pin(input).fuse(), secrets, BytesMut::new()),
        move |(mut input, secrets, mut pending)| async move {
            loop {
                let Some(chunk) = input.next().await else {
                    if pending.is_empty() {
                        return Ok(None);
                    }
                    let tail = pending.split().freeze();
                    return Ok(Some((tail, (input, secrets, pending))));
                };
                let chunk = chunk.map_err(|_| io::Error::other("Git upstream response ended early"))?;
                pending.extend_from_slice(&chunk);
                if secrets
                    .iter()
                    .any(|secret| pending.windows(secret.len()).any(|window| window == secret.as_slice()))
                {
                    return Err(io::Error::other(
                        "Git upstream response contained authorization material",
                    ));
                }
                let ready = pending.len().saturating_sub(retained);
                if ready > 0 {
                    let output = pending.split_to(ready).freeze();
                    return Ok(Some((output, (input, secrets, pending))));
                }
            }
        },
    )
}
