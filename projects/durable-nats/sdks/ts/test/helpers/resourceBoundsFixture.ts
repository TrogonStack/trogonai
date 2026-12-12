import { readFileSync } from "node:fs";
import { z } from "zod";

const count = z.number().int().nonnegative();

export const SdkCountsSchema = z.object({
  activeLocalRuns: count,
  resultWaits: count,
  resultWaitTimers: count,
  pollTimers: count,
  inspectTimers: count,
  listenerSubscriptions: count,
  listenerAddresses: count,
  listenerRegistrations: count,
  callbackAddresses: count,
  callbackRegistrations: count,
  subscriptionSubjects: count,
  subscriptions: count,
});

export const BackendCountsSchema = z.object({
  promises: count,
  tasks: count,
  schedules: count,
  retainedPromisePayloads: count,
});

export const LocalNetworkCountsSchema = z.object({
  promises: count,
  tasks: count,
  schedules: count,
  listenerAddresses: count,
  listenerRegistrations: count,
  callbackAddresses: count,
  callbackRegistrations: count,
  subscriptionSubjects: count,
  subscriptions: count,
  retainedPromisePayloads: count,
});

export const TransportCountsSchema = z.object({
  replySubscriptions: count,
  subscriptions: count,
  statusListeners: count,
  statusLoops: count,
});

export const WaitCountsSchema = z.object({
  activeResultWaits: count,
  resultWaitTimers: count,
  pollTimers: count,
  inspectTimers: count,
  listenerSubscriptions: count,
});

export const WorkerCountsSchema = z.object({
  started: z.boolean(),
  acceptingDeliveries: z.boolean(),
  deliverySubscriptions: count,
  statusSubscriptions: count,
  probeTimers: count,
  reconnectTimers: count,
  probeInFlight: count,
  heartbeatLoops: count,
  pendingHeartbeats: count,
  inFlight: count,
  heldDeliveries: count,
  activeDeliveries: count,
  admissionWaiters: count,
  blockedDeliveries: count,
  attemptCounts: count,
  suspendedWaits: count,
  requestOutageFailures: count,
  deliveryOutageFailures: count,
  runningHandlers: count,
  network: z.union([LocalNetworkCountsSchema, TransportCountsSchema]).optional(),
});

export const ClientCountsSchema = z.object({
  activeLocalRuns: count,
  waits: WaitCountsSchema,
  network: z
    .union([
      LocalNetworkCountsSchema,
      z.object({
        statusListeners: count,
        httpRequests: count,
        httpTimers: count,
        nats: TransportCountsSchema.optional(),
      }),
    ])
    .optional(),
});

export const LiveSnapshotSchema = z.object({
  client: z.object({
    activeLocalRuns: count,
    waits: WaitCountsSchema,
    httpRequests: count,
    httpTimers: count,
    nats: TransportCountsSchema.optional(),
  }),
  worker: WorkerCountsSchema.omit({ network: true }).extend({
    nats: TransportCountsSchema.optional(),
  }),
});

export const ResourceBoundsFixtureSchema = z.object({
  workload: z.object({
    offlineCyclesN: count,
    offlineCycles2N: count,
    abandonedN: count,
    abandoned2N: count,
    liveCyclesN: count,
    liveCycles2N: count,
  }),
  offline: z.object({
    suspendResumeSdk: SdkCountsSchema,
    suspendResumeBackendAtN: BackendCountsSchema,
    suspendResumeBackendAt2N: BackendCountsSchema,
    suspendResumeBackendPerCycle: BackendCountsSchema,
    abandonedAtN: LocalNetworkCountsSchema,
    abandonedAt2N: LocalNetworkCountsSchema,
    abandonedAfterSettlement: LocalNetworkCountsSchema,
    callerAfterWait: WaitCountsSchema,
    workerAfterStop: WorkerCountsSchema,
    retryAfterStop: WorkerCountsSchema,
    outageAfterStop: WorkerCountsSchema,
    workerStatusListenersAfterStop: count,
    workerSubscriptionsAfterStop: count,
    networkClose: LocalNetworkCountsSchema,
    clientClose: ClientCountsSchema,
  }),
  live: z.object({
    before: LiveSnapshotSchema,
    atN: LiveSnapshotSchema,
    at2N: LiveSnapshotSchema,
    workerAfterStop: WorkerCountsSchema,
    clientAfterClose: ClientCountsSchema,
  }),
});

export type ResourceBoundsFixture = z.infer<typeof ResourceBoundsFixtureSchema>;

const FIXTURE_URL = new URL(
  "../fixtures/resource-bounds/plateau.json",
  import.meta.url,
);

export function loadResourceBoundsFixture(): ResourceBoundsFixture {
  const raw = JSON.parse(readFileSync(FIXTURE_URL, "utf8")) as unknown;
  return ResourceBoundsFixtureSchema.parse(raw);
}
