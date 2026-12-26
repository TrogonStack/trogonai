/*
 * What a browser client and any of the console's service bridges agree on.
 * Requests and replies travel as the service's own protobuf messages; failures
 * travel as a small JSON body. The browser names no principal: the bridge adds it.
 */

export const protobufContentType = 'application/protobuf';

/**
 * `session` is the person signed in to the Console. `operator` is the name configured for the only person the Console
 * admits, who is signed in. `local-override` is a configured stand-in for local development, with nobody signed in.
 */
export type BridgeIdentitySource = 'session' | 'operator' | 'local-override';

/** `google.rpc.Code` numbers the bridges report, so the clients do not import them. */
export const rpcCode = {
  invalidArgument: 3,
  deadlineExceeded: 4,
  notFound: 5,
  permissionDenied: 7,
  resourceExhausted: 8,
  failedPrecondition: 9,
  unauthenticated: 16,
  internal: 13,
  unavailable: 14,
} as const;

export interface BridgeError {
  readonly code: number;
  /** The service's `ErrorInfo.reason`, or a bridge reason such as `SERVICE_UNAVAILABLE`. */
  readonly reason: string;
  readonly message: string;
}

export function parseBridgeError(value: unknown): BridgeError | undefined {
  if (typeof value !== 'object' || value === null || !('error' in value)) return undefined;
  const { error } = value;
  if (typeof error !== 'object' || error === null) return undefined;
  const { code, reason, message } = error as Record<string, unknown>;
  if (typeof code !== 'number' || typeof reason !== 'string' || typeof message !== 'string') return undefined;
  return { code, reason, message };
}
