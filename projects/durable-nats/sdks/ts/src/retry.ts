import {
  InterruptedError,
  isInfrastructureError,
  LeaseLostError,
  ResultWaitTimeoutError,
  RetryPolicyConfigurationError,
} from "./errors.js";
import {
  RETRY_AFTER_MAX_MS,
  RETRY_POLICY_ID_MAX_BYTES,
  type RetryFailureClass,
} from "./wire.js";

/** Where the application retry budget is accounted for one execution. */
export type RetryAttemptScope = "run-wide" | "worker-local";

/**
 * Retry policy for registered durable functions.
 *
 * The worker calls `policy.nextDelayMs(attempt)` to decide whether to retry.
 * - Returns a delay in milliseconds if the attempt should be retried.
 * - Returns null when attempts are exhausted (task should be rejected).
 */

export interface RetryPolicy {
  /** Returns the delay (ms) before the next attempt, or null if exhausted. */
  nextDelayMs(attempt: number): number | null;
  /**
   * Stable identity for a run-wide retry budget. Required for custom
   * policies; the built-in policies derive their own.
   */
  readonly policyId?: string;
}

export interface ExponentialOptions {
  /** Maximum number of attempts total (including the first). */
  maxAttempts?: number;
  /** Base delay in ms before the first retry. */
  baseDelayMs?: number;
  /** Maximum delay cap in ms. */
  maxDelayMs?: number;
  /** Backoff multiplier applied per retry. */
  multiplier?: number;
  /** If true, adds random jitter up to baseDelayMs to each delay. */
  jitter?: boolean;
}

/** Exponential back-off retry policy. */
export class Exponential implements RetryPolicy {
  private readonly maxAttempts: number;
  private readonly baseDelayMs: number;
  private readonly maxDelayMs: number;
  private readonly multiplier: number;
  private readonly jitter: boolean;

  constructor(opts: ExponentialOptions = {}) {
    this.maxAttempts = opts.maxAttempts ?? Number.MAX_SAFE_INTEGER;
    this.baseDelayMs = opts.baseDelayMs ?? 1_000;
    this.maxDelayMs = opts.maxDelayMs ?? 30_000;
    this.multiplier = opts.multiplier ?? 2;
    this.jitter = opts.jitter ?? false;
  }

  get policyId(): string {
    return [
      "exponential",
      `maxAttempts=${this.maxAttempts}`,
      `baseDelayMs=${this.baseDelayMs}`,
      `maxDelayMs=${this.maxDelayMs}`,
      `multiplier=${this.multiplier}`,
      `jitter=${this.jitter ? 1 : 0}`,
    ].join(";");
  }

  nextDelayMs(attempt: number): number | null {
    // attempt is 0-based: attempt=0 means first try (no delay), attempt=1 means first retry, etc.
    if (attempt >= this.maxAttempts) {
      return null;
    }
    if (attempt === 0) {
      return 0;
    }
    const base = Math.min(this.baseDelayMs * this.multiplier ** (attempt - 1), this.maxDelayMs);
    const jitter = this.jitter ? Math.random() * this.baseDelayMs : 0;
    return Math.min(base + jitter, this.maxDelayMs);
  }
}

/** Constant delay retry policy. */
export class Constant implements RetryPolicy {
  private readonly maxAttempts: number;
  private readonly delayMs: number;

  constructor(opts: { maxAttempts?: number; delayMs?: number } = {}) {
    this.maxAttempts = opts.maxAttempts ?? Number.MAX_SAFE_INTEGER;
    this.delayMs = opts.delayMs ?? 1_000;
  }

  get policyId(): string {
    return `constant;maxAttempts=${this.maxAttempts};delayMs=${this.delayMs}`;
  }

  nextDelayMs(attempt: number): number | null {
    if (attempt >= this.maxAttempts) {
      return null;
    }
    return attempt === 0 ? 0 : this.delayMs;
  }
}

/** Never-retry policy (single attempt, fail fast). */
export class Never implements RetryPolicy {
  readonly policyId = "never";

  nextDelayMs(attempt: number): number | null {
    return attempt === 0 ? 0 : null;
  }
}

/** Default retry policy: exponential with up to 3 attempts. */
export const defaultRetryPolicy: RetryPolicy = new Exponential({ maxAttempts: 3 });

function validatePolicyId(value: string): string {
  if (value.length === 0) {
    throw new RetryPolicyConfigurationError("retry policy id must not be empty", value);
  }
  if (new TextEncoder().encode(value).length > RETRY_POLICY_ID_MAX_BYTES) {
    throw new RetryPolicyConfigurationError(
      "retry policy id must be at most 256 bytes",
      value,
    );
  }
  if (value.includes("\0")) {
    throw new RetryPolicyConfigurationError(
      "retry policy id must not contain null bytes",
      value,
    );
  }
  return value;
}

/**
 * Stable identity of the registered policy that owns a run-wide budget.
 *
 * Built-in policies derive it from every configuration value. A custom policy
 * must declare `policyId` explicitly; the SDK never derives identity from the
 * constructor, object state, or method source, so editing `nextDelayMs` cannot
 * change the id of an in-flight run.
 */
export function retryPolicyId(policy: RetryPolicy): string {
  const policyId: unknown = policy.policyId;
  if (policyId === undefined) {
    throw new RetryPolicyConfigurationError(
      "custom retry policies must declare a non-empty policyId",
      undefined,
    );
  }
  if (typeof policyId !== "string") {
    throw new RetryPolicyConfigurationError(
      "custom retry policy policyId must be a string",
      undefined,
    );
  }
  return validatePolicyId(policyId);
}

/**
 * Rejects a custom policy without an explicit identity at the configuration
 * boundary, before any run can record it.
 */
export function assertRetryPolicyIdentity(policy: RetryPolicy): void {
  retryPolicyId(policy);
}

/**
 * Maps an application failure to the engine's retry envelope vocabulary.
 * Lease and infrastructure failures normally leave the task without a charge;
 * these arms cover values that reach the application retry path.
 */
function isNamedError(error: unknown, name: string): boolean {
  if (!(error instanceof Error)) return false;
  return error.name === name;
}

export function classifyRetryFailure(error: unknown): RetryFailureClass {
  if (error instanceof InterruptedError) return "unknown_provider_outcome";
  if (error instanceof ResultWaitTimeoutError) return "timeout";
  if (error instanceof LeaseLostError) return "lease_loss";
  if (isNamedError(error, "TimeoutError")) return "timeout";
  if (isNamedError(error, "AbortError")) return "cancellation";
  if (isInfrastructureError(error)) return "infrastructure";
  return "business";
}

/** Converts a policy delay to the engine's whole-millisecond retry window. */
export function retryAfterMs(delay: number): number {
  if (Number.isNaN(delay) || delay <= 0) return 0;
  if (!Number.isFinite(delay)) return RETRY_AFTER_MAX_MS;
  return Math.min(Math.floor(delay), RETRY_AFTER_MAX_MS);
}
