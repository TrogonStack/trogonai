# Generate scheduler bindings for an external Node project

Use a TrogonAI checkout pinned to the commit that built the scheduler service.
The scheduler template reads the local protobuf files and their locked Buf
dependencies. It produces ESM JavaScript and TypeScript declarations for use
outside the private `@trogonai/proto` workspace.

From the consuming ESM project, set `TROGONAI` to the checkout root and
`TROGONAI_COMMIT` to its full commit ID. Choose a fresh output directory.

```sh
set -eu
test "$(git -C "$TROGONAI" rev-parse HEAD)" = "$TROGONAI_COMMIT"
pnpm add --save-exact @bufbuild/protobuf@2.16.0
output="$PWD/src/gen/scheduler"
(
  cd "$TROGONAI/tsworkspace"
  mise exec -- pnpm --filter @trogonai/proto install --frozen-lockfile
  cd packages/proto
  mise exec -- buf generate --template buf.scheduler.gen.yaml --output "$output"
)
```

Import the generated modules directly. For example, a file under `src/` can
decode the scheduler's response to a command with the following function.

```ts
import { fromBinary } from '@bufbuild/protobuf';
import { StatusSchema } from './gen/scheduler/google/rpc/status_pb.js';
import { DecideResponseSchema } from './gen/scheduler/trogonai/decider/v1/decide_response_pb.js';

export function decodeDecision(payload: Uint8Array, hasServiceError: boolean) {
  return hasServiceError ? fromBinary(StatusSchema, payload) : fromBinary(DecideResponseSchema, payload);
}
```

Set `hasServiceError` from the presence of the `Nats-Service-Error-Code` header.
The `trogonai/scheduler/schedules/queries/v1/` directory contains the get and
list messages. The [scheduler contract](../../../docs/reference/scheduler.md)
describes subjects, caller identity and occurrence headers.
