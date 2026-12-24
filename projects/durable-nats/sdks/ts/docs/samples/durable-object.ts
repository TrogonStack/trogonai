import assert from "node:assert/strict";
import { Client, object } from "@durable-nats/sdk";

const account = object({
  name: "account",
  initialState: { balance: 0 },
  handlers: {
    deposit(ctx, amount: number) {
      if (!Number.isSafeInteger(amount) || amount <= 0) throw new RangeError("Invalid deposit");
      ctx.state.balance += amount;
      return ctx.state.balance;
    },
  },
  views: {
    balance(ctx) {
      return ctx.state.balance;
    },
  },
});

const client = process.env["DURABLE_NATS_E2E"] === "1"
  ? await Client.connect({
      group: "object-example",
      natsUrl: process.env["DURABLE_NATS_URL"] ?? "nats://127.0.0.1:4222",
      httpUrl: process.env["DURABLE_NATS_HTTP_URL"] ?? "http://127.0.0.1:8080",
    })
  : Client.local();

try {
  const alice = client.object(account, "alice");
  const bob = client.object(account, "bob");
  const first = { commandId: "payment-1" };
  assert.equal(await alice.call("deposit", 10, first), 10);
  assert.equal(await alice.call("deposit", 5, { commandId: "payment-2" }), 15);
  const receipt = await alice.call("deposit", 10, first);
  const balance = await alice.view("balance");
  assert.equal(receipt, 10);
  assert.equal(balance, 15);
  assert.equal(await bob.view("balance"), 0);
  console.log({ receipt, balance });
} finally {
  await client.close();
}
