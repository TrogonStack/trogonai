/**
 * Batch replay: re-runs every pending root run of one function against the
 * registered code, using only promise.search and promise.get.
 */

import type { Network } from "./network.js";
import type { Codec } from "./codec.js";
import type { FunctionRegistry } from "./registry.js";
import type {
  DurablePromise,
  PromiseSearchData,
  PromiseSearchResponseData,
  RequestEnvelope,
} from "./wire.js";
import { replay, type ReplayOutcome, type ReplayReport } from "./replay.js";

export interface ReplayPendingOptions {
  network: Network;
  /** Registry that holds the code about to be deployed. */
  registry: FunctionRegistry;
  /** Registered name of the function whose pending runs are replayed. */
  fnName: string;
  codec?: Codec;
  /** Promises requested per search page. Defaults to the server's page size. */
  pageSize?: number;
  /** Maximum number of runs to replay. Defaults to all of them. */
  limit?: number;
}

export type OutcomeCounts = Record<ReplayOutcome["type"], number>;

export interface ReplayPendingSummary {
  fnName: string;
  runs: ReplayReport[];
  counts: OutcomeCounts;
  /** True only when the complete inventory was inspected without divergence or new effects. */
  safeToDeploy: boolean;
  /** True when the limit stopped the scan before every pending run was seen. */
  truncated: boolean;
  /** True when pagination returned an internally inconsistent inventory. */
  inventoryUncertain: boolean;
}

/** A root run carries no `workflow:parent` tag; every child, marker and recorded value does. */
export function isRootRun(promise: DurablePromise): boolean {
  return promise.tags["workflow:parent"] === undefined;
}

export async function replayPending(opts: ReplayPendingOptions): Promise<ReplayPendingSummary> {
  const runs: ReplayReport[] = [];
  const counts: OutcomeCounts = { completed: 0, failed: 0, diverged: 0, "new-effect": 0, frontier: 0 };
  let truncated = false;
  let inventoryUncertain = false;
  let cursor: string | undefined;
  let inventoryToken: string | undefined;
  let inventoryRevision: number | undefined;
  let inventoryCount: number | undefined;
  const seenRootIds = new Set<string>();
  let lastRootId: string | undefined;

  scan: do {
    const page = await searchPending(opts, cursor, inventoryToken);
    if (
      page.inventoryToken === undefined ||
      page.inventoryRevision === undefined ||
      page.inventoryCount === undefined ||
      page.inventoryComplete === undefined ||
      page.inventoryComplete !== (page.cursor === undefined) ||
      (inventoryToken !== undefined && page.inventoryToken !== inventoryToken) ||
      (inventoryRevision !== undefined && page.inventoryRevision !== inventoryRevision) ||
      (inventoryCount !== undefined && page.inventoryCount !== inventoryCount)
    ) {
      inventoryUncertain = true;
    }
    inventoryToken = page.inventoryToken;
    inventoryRevision = page.inventoryRevision;
    inventoryCount = page.inventoryCount;
    if (
      opts.pageSize !== undefined &&
      page.promises.length >= opts.pageSize &&
      page.cursor === undefined
    ) {
      inventoryUncertain = true;
    }
    for (const promise of page.promises) {
      if (!isRootRun(promise)) continue;
      if (seenRootIds.has(promise.id) || (lastRootId !== undefined && promise.id <= lastRootId)) {
        inventoryUncertain = true;
      }
      seenRootIds.add(promise.id);
      lastRootId = promise.id;
      if (opts.limit !== undefined && runs.length >= opts.limit) {
        truncated = true;
        break scan;
      }
      const report = await replay({
        network: opts.network,
        registry: opts.registry,
        rootId: promise.id,
        ...(opts.codec ? { codec: opts.codec } : {}),
      });
      runs.push(report);
      counts[report.outcome.type]++;
    }
    cursor = page.cursor;
  } while (cursor !== undefined);

  return {
    fnName: opts.fnName,
    runs,
    counts,
    safeToDeploy:
      !truncated && !inventoryUncertain && counts.diverged === 0 && counts["new-effect"] === 0,
    truncated,
    inventoryUncertain,
  };
}

async function searchPending(
  opts: ReplayPendingOptions,
  cursor: string | undefined,
  inventoryToken: string | undefined,
): Promise<PromiseSearchResponseData> {
  const env: RequestEnvelope<PromiseSearchData> = {
    kind: "promise.search",
    head: { corrId: "", version: "" },
    data: {
      state: "pending",
      tags: { "workflow:fn": opts.fnName },
      ...(opts.pageSize !== undefined ? { limit: opts.pageSize } : {}),
      ...(cursor !== undefined ? { cursor } : {}),
      ...(inventoryToken !== undefined ? { inventoryToken } : {}),
    },
  };
  const resp = await opts.network.send<PromiseSearchData, PromiseSearchResponseData>(env);
  return { ...resp.data, promises: resp.data.promises ?? [] };
}
