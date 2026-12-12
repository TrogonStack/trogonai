import {
  EngineDiscoveryError,
  EngineIncompatibleError,
  EngineUnavailableError,
  NetworkError,
  statusOf,
} from "./errors.js";
import { assertRetryPolicyIdentity, Exponential, type RetryPolicy } from "./retry.js";
import { VERSION } from "./wire.js";
import type { EngineInfo, RequestEnvelope, ResponseEnvelope } from "./wire.js";
import type { Network, NetworkRequestOptions } from "./network.js";

export const ENGINE_INFO_KIND = "engine.info";
export const ENGINE_INFO_CAPABILITY = "engine.info.v1";
export const ENGINE_INFO_SCOPE = "responding_instance";

export type EngineDiscoveryTransport = "connect" | "nats";

export interface EngineDiscoveryOptions {
  /** Request path. Defaults to Connect for a Client and the native path otherwise. */
  transport?: EngineDiscoveryTransport | undefined;
  /** Total caller budget for all attempts. */
  timeoutMs?: number | undefined;
  /** Cancels discovery and aborts an in-flight request. */
  signal?: AbortSignal | undefined;
  /** Bounded retry policy for transient failures. false performs one attempt. */
  retry?: RetryPolicy | false | undefined;
}

export const defaultEngineDiscoveryRetry: RetryPolicy = new Exponential({
  maxAttempts: 3,
  baseDelayMs: 100,
  maxDelayMs: 1_000,
  multiplier: 2,
});

/**
 * Read the capability contract of the engine instance that answers.
 *
 * A 400, 404, or 501 response means the engine predates discovery and is
 * incompatible. Timeouts, rate limits, 5xx responses, and transport failures
 * are retried within the configured bound. Authentication and authorization
 * failures retain their transport error.
 */
export async function discoverEngine(
  network: Network,
  options: EngineDiscoveryOptions = {},
): Promise<EngineInfo> {
  const transport = options.transport ?? "connect";
  if (transport !== "connect" && transport !== "nats") {
    throw new RangeError(`unknown engine discovery transport: ${String(transport)}`);
  }
  const timeoutMs = normalizeTimeout(options.timeoutMs);
  const retry = options.retry === undefined ? defaultEngineDiscoveryRetry : options.retry;
  if (retry !== false) assertRetryPolicyIdentity(retry);
  const controller = new AbortController();
  const callerSignal = options.signal;
  let timedOut = false;

  if (callerSignal?.aborted) throw abortReason(callerSignal);

  const onCallerAbort = (): void => controller.abort(abortReason(callerSignal));
  callerSignal?.addEventListener("abort", onCallerAbort, { once: true });

  let onCancelledAbort: (() => void) | undefined;

  let timeoutHandle: ReturnType<typeof setTimeout> | undefined;
  let timeoutReject: ((reason: unknown) => void) | undefined;
  const timeout = new Promise<never>((_, reject) => {
    timeoutReject = reject;
  });
  if (timeoutMs !== undefined) {
    timeoutHandle = setTimeout(() => {
      timedOut = true;
      timeoutReject?.(new EngineUnavailableError(
        `engine discovery timed out after ${timeoutMs} ms`,
      ));
      controller.abort();
    }, timeoutMs);
  }

  const cancelled = new Promise<never>((_, reject) => {
    onCancelledAbort = (): void => reject(abortReason(callerSignal));
    if (callerSignal) {
      if (callerSignal.aborted) onCancelledAbort();
      else callerSignal.addEventListener("abort", onCancelledAbort, { once: true });
    }
  });

  try {
    const attempt = (): Promise<EngineInfo> => discoverEngineAttempt(network, {
      transport,
      signal: controller.signal,
    });
    return await Promise.race([
      withDiscoveryRetry(attempt, retry, controller.signal),
      cancelled,
      timeout,
    ]);
  } catch (error) {
    if (timedOut) {
      throw error;
    }
    if (callerSignal?.aborted || isAbortError(error)) throw abortReason(callerSignal, error);
    throw error;
  } finally {
    clearTimeout(timeoutHandle);
    callerSignal?.removeEventListener("abort", onCallerAbort);
    if (onCancelledAbort) {
      callerSignal?.removeEventListener("abort", onCancelledAbort);
    }
    controller.abort();
  }
}

async function discoverEngineAttempt(
  network: Network,
  options: { transport: EngineDiscoveryTransport; signal: AbortSignal },
): Promise<EngineInfo> {
  const envelope: RequestEnvelope<Record<string, never>> = {
    kind: ENGINE_INFO_KIND,
    head: { corrId: "", version: VERSION },
    data: {},
  };
  const requestOptions: NetworkRequestOptions = { signal: options.signal };

  let response: ResponseEnvelope<unknown>;
  try {
    response = options.transport === "nats" && network.sendViaNats
      ? await network.sendViaNats(envelope, requestOptions)
      : await network.send(envelope, requestOptions);
  } catch (error) {
    if (isAbortError(error)) throw error;
    if (error instanceof EngineDiscoveryError) throw error;
    throw transportFailure(error);
  }

  const status = response?.head?.status;
  if (typeof status !== "number") {
    throw new EngineIncompatibleError("engine returned a malformed discovery reply");
  }
  if (status >= 400 || status === 0) {
    throw statusFailure(status, response.data);
  }

  try {
    return parseEngineInfo(response.data);
  } catch (error) {
    if (error instanceof EngineIncompatibleError) throw error;
    throw new EngineIncompatibleError("engine returned invalid discovery data", {
      cause: error,
    });
  }
}

function parseEngineInfo(value: unknown): EngineInfo {
  if (!value || typeof value !== "object") {
    throw new EngineIncompatibleError("engine returned invalid discovery data");
  }
  const raw = value as Record<string, unknown>;
  const capabilities = raw["capabilities"] ?? [];
  if (!Array.isArray(capabilities) || !capabilities.every((item) => typeof item === "string")) {
    throw new EngineIncompatibleError("engine returned invalid discovery capabilities");
  }
  const info: EngineInfo = {
    protocolVersion: requiredString(raw, "protocolVersion"),
    engineVersion: requiredString(raw, "engineVersion"),
    instanceId: requiredString(raw, "instanceId"),
    capabilities: [...capabilities],
    scope: requiredString(raw, "scope"),
  };
  return info;
}

function requiredString(raw: Record<string, unknown>, key: string): string {
  const value = raw[key];
  if (typeof value !== "string") {
    throw new EngineIncompatibleError(`engine discovery response has no ${key}`);
  }
  return value;
}

function transportFailure(error: unknown): Error {
  const status = statusOf(error);
  if (status !== undefined) {
    if (status === 400 || status === 404 || status === 501) {
      return statusFailure(status, undefined, error);
    }
    if (status === 0 || status === 408 || status === 429 || status >= 500) {
      return statusFailure(status, undefined, error);
    }
    return error instanceof Error ? error : new Error(`server error: status ${status}`);
  }
  if (error instanceof NetworkError) {
    return new EngineUnavailableError(`engine discovery unavailable: ${error.message}`, {
      reason: error,
      status,
    });
  }
  return new EngineUnavailableError("engine discovery unavailable", { reason: error });
}

function statusFailure(status: number, data: unknown, cause?: unknown): Error {
  if (status === 400 || status === 404 || status === 501) {
    return new EngineIncompatibleError(
      `engine does not support ${ENGINE_INFO_KIND}: status=${status}`,
      { status, cause },
    );
  }
  if (status === 0 || status === 408 || status === 429 || status >= 500) {
    return new EngineUnavailableError(
      `engine discovery failed: status=${status}`,
      { status, reason: cause ?? data },
    );
  }
  return Object.assign(new Error(`server error: status ${status}`), {
    response: {
      kind: ENGINE_INFO_KIND,
      head: { corrId: "", status, version: VERSION },
      data,
    },
  });
}

async function withDiscoveryRetry(
  attempt: () => Promise<EngineInfo>,
  retry: RetryPolicy | false,
  signal: AbortSignal,
): Promise<EngineInfo> {
  let retryIndex = 0;
  while (true) {
    if (signal.aborted) throw abortReason(signal);
    try {
      return await attempt();
    } catch (error) {
      if (signal.aborted || isAbortError(error)) throw abortReason(signal, error);
      if (!(error instanceof EngineUnavailableError) || retry === false) throw error;
      const delay = retry.nextDelayMs(retryIndex + 1);
      if (delay === null) throw error;
      retryIndex++;
      await abortableSleep(delay, signal);
    }
  }
}

function abortableSleep(milliseconds: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.reject(abortReason(signal));
  if (!Number.isFinite(milliseconds) || milliseconds < 0) {
    return Promise.reject(new RangeError("retry delay must be a finite non-negative number"));
  }
  if (milliseconds === 0) return Promise.resolve();

  return new Promise<void>((resolve, reject) => {
    const timer = setTimeout(done, milliseconds);
    signal.addEventListener("abort", onAbort, { once: true });

    function onAbort(): void {
      clearTimeout(timer);
      signal.removeEventListener("abort", onAbort);
      reject(abortReason(signal));
    }

    function done(): void {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }
  });
}

function normalizeTimeout(value: number | undefined): number | undefined {
  if (value === undefined) return undefined;
  if (!Number.isFinite(value) || value < 0) {
    throw new RangeError("engine discovery timeoutMs must be a finite non-negative number");
  }
  return Math.floor(value);
}

function isAbortError(error: unknown): boolean {
  return error instanceof Error && error.name === "AbortError";
}

function abortReason(signal?: AbortSignal, fallback?: unknown): unknown {
  if (signal?.reason !== undefined) return signal.reason;
  if (fallback !== undefined) return fallback;
  const error = new Error("engine discovery cancelled by caller");
  error.name = "AbortError";
  return error;
}
