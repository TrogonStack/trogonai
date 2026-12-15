import { defineConfig } from "vitest/config";
import { E2E_HOOK_TIMEOUT_MS } from "./test/helpers/fixtureBudget.ts";

export default defineConfig({
  test: {
    include: ["test/**/*.test.ts"],
    environment: "node",
    ...(process.env["DURABLE_NATS_E2E"] === "1" ? { hookTimeout: E2E_HOOK_TIMEOUT_MS } : {}),
    testTimeout: 120_000,
  },
});
