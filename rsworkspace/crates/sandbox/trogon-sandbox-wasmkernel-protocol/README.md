# wasmkernel host protocol

`trogon-sandbox-wasmkernel-protocol` holds the messages between the wasmkernel worker and
[`trogon-sandbox-wasmkernel-host`](../trogon-sandbox-wasmkernel-host/README.md), the process that runs one lease's
sandbox. The worker writes `WorkerMessage` frames to the host's stdin and reads `HostMessage` frames from its stdout.
The crate does not depend on wasmtime.

## Frames

A frame is the message's length and the payload's length, each a little-endian `u32`, then the message as JSON, then
the payload as raw bytes. A message is at most 1 MiB and a payload at most 16 MiB; a reader refuses more from the first
eight bytes. File contents, stdin and output travel as payload. A payload behind a message that takes none, an unknown
field and an unknown message are errors.

`Frame::read_from` and `Frame::write_to` serve blocking streams. For other I/O, read `FramePrefix::BYTES`, parse them,
read `FramePrefix::body_bytes` more and call `Frame::decode`.

## Order

1. Each side first sends `hello` with its version. Different versions refuse each other.
2. The host sends `ready` once the sandbox runs, with the operator's limits. The worker sends requests after it.
3. The worker names each request with an id. Replies to different ids can interleave, and an id is free again after its
   last reply.
4. The worker closes stdin to end the host and its sandbox.

| Worker message | Payload | Answer |
| --- | --- | --- |
| `run` | stdin | `started`, any number of `output`, then `exited` |
| `kill` | | the run's own `exited`, with `interrupted` |
| `read_file` | | `file`, with the content as payload |
| `write_file` | content | `written` |
| `save` | | `saved`, with the file, its digest and its size |

A request that fails is answered by `error` with its id. An `error` without an id means the host has failed and ends.

`Debug` of a command, of variables and of a frame never shows their text, and a decoding error names only a position.
