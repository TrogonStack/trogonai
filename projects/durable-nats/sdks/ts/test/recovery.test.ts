import { readFileSync } from "node:fs";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { z } from "zod";
import {
  Context,
  LocalClock,
  LocalNetwork,
  NatsNetwork,
  VERSION,
  Worker,
  defaultCodec,
  workerSubject,
  type Network,
} from "../src/index.ts";
import type { Effect } from "../src/coroutine.ts";
import type { DurablePromise, Value } from "../src/wire.ts";
import { externalWaitCreateData } from "../src/waits.ts";
import { createLiveRun, type LiveEngine } from "./helpers/liveHarness.ts";
import { executeMessage, readPromise } from "./operationalEventsTestUtils.ts";

const HEAD = { corrId: "", version: "" };
const E2E = process.env["DURABLE_NATS_E2E"] === "1";

interface RecoveryStep {
  id: string;
  kind: "step" | "external";
  provider?: string;
  wait?: string;
  result?: unknown;
  childSteps?: RecoveryStep[];
}

const stepSchema: z.ZodType<RecoveryStep> = z.lazy(() =>
  z.object({
    id: z.string(),
    kind: z.enum(["step", "external"]),
    provider: z.string().optional(),
    wait: z.string().optional(),
    result: z.unknown().optional(),
    childSteps: z.array(stepSchema).optional(),
  }),
);

const caseSchema = z.object({
  id: z.string(),
  title: z.string(),
  workflow: z.object({
    name: z.string(),
    shape: z.enum(["step-then-external-wait", "external-wait", "step", "nested-step-then-external-wait"]),
    steps: z.array(stepSchema),
    input: z.object({ param: z.unknown() }).optional(),
  }),
  injection: z.object({
    crashAt: z.string(),
    restart: z.string(),
    preSettle: z.array(z.object({ wait: z.string(), value: z.unknown() })).optional(),
    settleAfterRestart: z.object({ wait: z.string(), value: z.unknown() }).optional(),
    redeliverAfterRestart: z.boolean().optional(),
  }),
  expect: z.object({
    rootState: z.enum(["resolved", "rejected"]),
    result: z.unknown().optional(),
    error: z.object({ workflowError: z.string(), field: z.string() }).optional(),
    stepExecutions: z.record(z.string(), z.number()),
    providerCalls: z.record(z.string(), z.number()),
  }),
});

const fixtureSchema = z.object({
  schema: z.literal(1),
  description: z.string(),
  cases: z.array(caseSchema),
});

type RecoveryCase = z.infer<typeof caseSchema>;

interface Observation {
  rootState: string;
  result?: unknown;
  error?: { workflowError?: string; field?: string };
  stepExecutions: Record<string, number>;
  providerCalls: Record<string, number>;
}

const fixture = fixtureSchema.parse(
  JSON.parse(readFileSync(new URL("../../../conformance/recovery/cases.json", import.meta.url), "utf8")),
);

function flattenSteps(steps: readonly RecoveryStep[]): RecoveryStep[] {
  return steps.flatMap((step) => [step, ...flattenSteps(step.childSteps ?? [])]);
}

async function runRecoveryCase(
  mode: "local" | "live",
  testCase: RecoveryCase,
  engine?: LiveEngine,
): Promise<Observation> {
  const group = `recovery-${testCase.id}`;
  const rootId = `${group}-root`;
  const clock = mode === "local" ? new LocalClock(1_700_000_000_000) : undefined;
  const network: Network =
    mode === "local"
      ? new LocalNetwork({ clock })
      : await NatsNetwork.connect({ url: engine!.natsUrl }, group);
  const target = mode === "local" ? `workers.${group}` : `nats://${workerSubject(group)}`;
  const now = (): number => (mode === "local" ? clock!.now() : Date.now());
  const stepExecutions: Record<string, number> = {};
  const providerCalls: Record<string, number> = {};
  for (const step of flattenSteps(testCase.workflow.steps)) {
    if (step.kind === "step") stepExecutions[step.id] = 0;
    if (step.provider !== undefined) providerCalls[step.provider] = 0;
  }

  const waitId = (wait: string): string => `${rootId}.wait.${wait}`;
  const providerName = (id: string): string => `provider.${id}`;
  const childName = (id: string): string => `child.${id}`;
  const stepFunctions = new Map<string, (...args: unknown[]) => unknown>();

  function named<T extends (...args: never[]) => unknown>(name: string, fn: T): T {
    Object.defineProperty(fn, "name", { value: name });
    return fn;
  }

  function* runChildStep(ctx: Context, step: RecoveryStep): Generator<Effect, unknown, unknown> {
    if (step.kind === "external") {
      return yield* ctx.external(waitId(step.wait!));
    }
    if (step.childSteps !== undefined && step.childSteps.length > 0) {
      const fn = stepFunctions.get(childName(step.id));
      if (fn === undefined) throw new Error(`missing child function for ${step.id}`);
      return yield* ctx.step(fn);
    }
    const fn = stepFunctions.get(providerName(step.id));
    if (fn === undefined) throw new Error(`missing provider function for ${step.id}`);
    return yield* ctx.step(fn);
  }

  function registerAll(worker: Worker): void {
    const registerStep = (step: RecoveryStep): void => {
      if (step.kind !== "step") return;
      if (step.childSteps !== undefined && step.childSteps.length > 0) {
        const name = childName(step.id);
        const fn = named(name, function* (ctx: Context) {
          stepExecutions[step.id] = (stepExecutions[step.id] ?? 0) + 1;
          const results: Record<string, unknown> = {};
          for (const child of step.childSteps ?? []) {
            results[child.id] = yield* runChildStep(ctx, child);
          }
          return results;
        });
        stepFunctions.set(name, fn);
        worker.register(name, fn);
        for (const child of step.childSteps) registerStep(child);
        return;
      }
      const provider = step.provider;
      if (provider === undefined) throw new Error(`step ${step.id} has no provider`);
      const name = providerName(step.id);
      const fn = named(name, async () => {
        stepExecutions[step.id] = (stepExecutions[step.id] ?? 0) + 1;
        providerCalls[provider] = (providerCalls[provider] ?? 0) + 1;
        return step.result;
      });
      stepFunctions.set(name, fn);
      worker.register(name, fn);
    };

    for (const step of testCase.workflow.steps) registerStep(step);
    worker.register(testCase.workflow.name, function* (ctx: Context) {
      const results: Record<string, unknown> = {};
      for (const step of testCase.workflow.steps) {
        results[step.id] = yield* runChildStep(ctx, step);
      }
      const only = testCase.workflow.steps[0];
      return testCase.workflow.steps.length === 1 && only !== undefined ? results[only.id] : results;
    });
  }

  async function startWorker(pid: string): Promise<Worker> {
    const worker = Worker.createLocal(network, group, pid, { ttl: 60_000 });
    registerAll(worker);
    await worker.start();
    return worker;
  }

  async function startRoot(): Promise<number> {
    const param =
      testCase.workflow.input?.param !== undefined
        ? (testCase.workflow.input.param as Value)
        : defaultCodec.encode([]);
    const action = {
      kind: "promise.create",
      head: { corrId: "", version: VERSION },
      data: {
        id: rootId,
        timeoutAt: now() + 600_000,
        param,
        tags: {
          "workflow:fn": testCase.workflow.name,
          "workflow:target": target,
        },
      },
    };
    const response = await network.send<unknown, { task: { version: number } }>({
      kind: "task.create",
      head: HEAD,
      data: { pid: "starter", ttl: 60_000, action },
    });
    await network.send({
      kind: "task.release",
      head: HEAD,
      data: { id: rootId, version: response.data.task.version },
    });
    return response.data.task.version;
  }

  async function settleWait(wait: string, value: unknown): Promise<void> {
    const id = waitId(wait);
    await network.send({ kind: "promise.create", head: HEAD, data: externalWaitCreateData(id) });
    await network.send({
      kind: "promise.settle",
      head: HEAD,
      data: { id, state: "resolved", value: defaultCodec.encode(value) },
    });
  }

  async function waitForPromise(
    id: string,
    predicate: (promise: DurablePromise) => boolean,
    timeoutMs = 15_000,
  ): Promise<DurablePromise> {
    const deadline = Date.now() + timeoutMs;
    while (true) {
      const promise = await readPromise(network, id).catch(() => undefined);
      if (promise !== undefined && predicate(promise)) return promise;
      if (Date.now() >= deadline) throw new Error(`timed out waiting for ${id}`);
      await new Promise<void>((resolve) => setTimeout(resolve, 20));
    }
  }

  function observe(root: DurablePromise): Observation {
    const observation: Observation = {
      rootState: root.state,
      stepExecutions,
      providerCalls,
    };
    if (root.state === "resolved") {
      observation.result = defaultCodec.decode(root.value);
    } else if (root.state === "rejected") {
      observation.error = {
        workflowError: root.value.headers?.["workflow:error"],
        field: root.value.headers?.["workflow:decode_field"],
      };
    }
    return observation;
  }

  let worker: Worker | undefined;
  try {
    for (const pre of testCase.injection.preSettle ?? []) {
      await settleWait(pre.wait, pre.value);
    }

    worker = await startWorker("worker-1");
    const releasedVersion = await startRoot();

    if (testCase.workflow.shape === "step") {
      const root = await waitForPromise(rootId, (promise) => promise.state !== "pending");
      if (testCase.injection.redeliverAfterRestart === true) {
        await worker.stop();
        worker = await startWorker("worker-2");
        await network.publish(
          `workers.${group}`,
          executeMessage(rootId, releasedVersion + 1),
        );
        await new Promise<void>((resolve) => setTimeout(resolve, 100));
        return observe(await readPromise(network, rootId));
      }
      return observe(root);
    }

    if (testCase.workflow.shape === "external-wait") {
      return observe(await waitForPromise(rootId, (promise) => promise.state !== "pending"));
    }

    const externalIndex = testCase.workflow.steps.findIndex((step) => step.kind === "external");
    if (externalIndex < 0) throw new Error(`case ${testCase.id} has no external wait step`);
    const externalStep = testCase.workflow.steps[externalIndex]!;
    await waitForPromise(waitId(externalStep.wait!), (promise) => promise.state === "pending");
    for (let index = 0; index < externalIndex; index++) {
      await waitForPromise(`${rootId}.${index}`, (promise) => promise.state !== "pending");
    }

    await worker.stop();
    worker = await startWorker("worker-2");
    const settle = testCase.injection.settleAfterRestart;
    if (settle === undefined) throw new Error(`case ${testCase.id} has no settlement after restart`);
    await settleWait(settle.wait, settle.value);
    await network.publish(
      `workers.${group}`,
      executeMessage(rootId, releasedVersion + 1),
    );
    return observe(await waitForPromise(rootId, (promise) => promise.state !== "pending"));
  } finally {
    await worker?.stop();
    await network.close();
  }
}

function check(testCase: RecoveryCase, observed: Observation): void {
  expect(observed.rootState).toBe(testCase.expect.rootState);
  if (testCase.expect.result !== undefined) {
    expect(observed.result).toEqual(testCase.expect.result);
  }
  if (testCase.expect.error !== undefined) {
    expect(observed.error).toEqual(testCase.expect.error);
  }
  expect(observed.stepExecutions).toEqual(testCase.expect.stepExecutions);
  expect(observed.providerCalls).toEqual(testCase.expect.providerCalls);
}

describe("recovery cases against the local backend", () => {
  for (const testCase of fixture.cases) {
    it(testCase.title, async () => {
      check(testCase, await runRecoveryCase("local", testCase));
    });
  }
});

describe.skipIf(!E2E)("recovery cases against a live engine", () => {
  const live = createLiveRun();
  let engine: LiveEngine | undefined;

  beforeAll(async () => {
    engine = await live.start();
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    await live.close();
  });

  for (const testCase of fixture.cases) {
    it(testCase.title, async () => {
      if (!engine) throw new Error("live engine did not start");
      check(testCase, await runRecoveryCase("live", testCase, engine));
    });
  }
});
