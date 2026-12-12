# Getting started

## Install

```sh
cd sdks/ts
pnpm install --frozen-lockfile
pnpm run build
# From your application, install the SDK from this checkout.
# pnpm add /path/to/durable-execution/sdks/ts
```

The SDK depends on `@nats-io/transport-node` for NATS connectivity. It is
listed as a production dependency and installed automatically.

> Note: the package is **ESM-only** (`"type": "module"` in `package.json`).
> Use `import`; `require()` is not supported. Set `"type": "module"` in your
> own `package.json` or use `.mjs` file extensions.

Use Node.js 22.7 or newer. Run TypeScript examples natively with `node --experimental-transform-types example.ts`.

## Running the server

The TypeScript SDK talks to the `durable-nats` server over NATS. For server
setup and configuration see the [root README](../../../README.md).

For tests and local development you do **not** need the server; use
`Client.local()` instead (see [First example](#first-example) below).

## Connect-RPC request transport

All requests travel over HTTP via the Connect-RPC gateway (`durable-nats connect-serve`).
Work delivery (execute/unblock subscriptions) stays on NATS. Both URLs are required:

```ts
const client = await Client.connect({
  natsUrl: "nats://127.0.0.1:4222",
  httpUrl: "http://127.0.0.1:8080",
  group: "my-workers",
});
```

Start the gateway alongside the server:

```sh
durable-nats serve --nats-url nats://127.0.0.1:4222 --partitions 1 &
durable-nats connect-serve --nats-url nats://127.0.0.1:4222 --http-addr 127.0.0.1:8080
```

## First example

### In-process backend (no server required)

The simplest path: functions execute inside the same Node.js process.
Good for local development and unit tests.

```ts
import { Client } from "@durable-nats/sdk";

const client = Client.local({ group: "demo" });

// Register a handler.
// The first argument is always Context; subsequent arguments are the call args.
client.register("add", async (_ctx, a: unknown, b: unknown) => {
  return (a as number) + (b as number);
});

// Start the function durably. The first argument is a unique execution ID.
// Calling workflows.start() again with the same ID is idempotent.
const handle = await client.workflows.start("add-once", "add", [3, 4]);

// Await the settled value.
const result = await handle.result();
process.stdout.write(`${JSON.stringify(result)}\n`); // 7

await client.close();
```

### NATS-backed server

Connect to a running `durable-nats` server and dispatch work to a separate
worker process.

**Client process**: submits work and awaits results:

```ts
import { Client } from "@durable-nats/sdk";

const client = await Client.connect({
  natsUrl: "nats://127.0.0.1:4222",
  httpUrl: "http://127.0.0.1:8080",
  group: "my-workers",
  // origin defaults to group; set explicitly for multi-client setups
  origin: "my-client",
});

const handle = await client.workflows.start(
  "invoice-42",      // unique, stable execution ID
  "processInvoice",  // registered function name
  [42],              // args array
);

const result = await handle.result();
process.stdout.write(`${JSON.stringify(result)}\n`);

await client.close();
```

**Worker process**: subscribes to the NATS subject and runs handlers:

```ts
import { Worker } from "@durable-nats/sdk";

const worker = await Worker.connect({
  url: "nats://127.0.0.1:4222",
  group: "my-workers",
  pid: "worker-1",
});

worker.register("processInvoice", async (_ctx, invoiceId: unknown) => {
  // business logic here
  return { paid: true, invoiceId };
});

await worker.start();
// worker now blocks, consuming execute messages from `workers.my-workers`
```

> Note: the server routes execute messages to the NATS subject
> `workers.<group>`. The `workflow:target` tag in the promise must be
> `nats://workers.<group>` for NATS backends. `Client.workflows.start()` sets
> this tag automatically. If you construct tasks manually, this is the field
> that routes the work.

## Generator workflows

For multi-step workflows that must survive crashes and restarts, use generator
functions:

```ts
// Runnable source: docs/samples/onboarding-workflow.ts
import { Client } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

const client = Client.local({ group: "wf" });

async function fetchUser(_ctx: unknown, id: unknown) {
  return { id, name: "Alice" };
}

async function sendEmail(_ctx: unknown, user: unknown) {
  return { sent: true };
}

client.register(
  "onboard",
  function* (ctx: Context, userId: unknown) {
    // Each yield* is a durable checkpoint.
    const user: { id: unknown; name: string } = yield* ctx.step(fetchUser, userId);
    const receipt: { sent: boolean } = yield* ctx.step(sendEmail, user);
    return receipt;
  },
);

const handle = await client.workflows.start("onboard-alice", "onboard", ["alice-1"]);
const result = await handle.result();
process.stdout.write(`${JSON.stringify(result)}\n`); // { sent: true }

await client.close();
```

See [docs/workflows.md](workflows.md) for the full generator model.
