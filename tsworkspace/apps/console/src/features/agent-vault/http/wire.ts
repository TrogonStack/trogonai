/*
 * What the browser and the console's Agent Vault bridge agree on. Commands and
 * queries travel as the service's own protobuf messages; failures travel as a
 * small JSON body. The browser names no principal: the bridge adds it.
 */

export const agentVaultBridgePath = '/__console/agent-vault';
export const protobufContentType = 'application/protobuf';

export interface BridgeAgent {
  readonly agentId: string;
  readonly name: string;
}

/** Who the bridge acts as and the agents a grant can name. */
export interface BridgeIdentity {
  readonly principalId: string;
  /** `session` is the person signed in to the Console; `local-override` is a configured stand-in for local development. */
  readonly source: 'session' | 'local-override';
  readonly agents: readonly BridgeAgent[];
}

/** `google.rpc.Code` numbers the bridge reports, so the client does not import them. */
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

export function parseBridgeIdentity(value: unknown): BridgeIdentity | undefined {
  if (typeof value !== 'object' || value === null) return undefined;
  const { principalId, source, agents } = value as Record<string, unknown>;
  if (typeof principalId !== 'string' || !Array.isArray(agents)) return undefined;
  if (source !== 'session' && source !== 'local-override') return undefined;
  const parsed: BridgeAgent[] = [];
  for (const agent of agents) {
    if (typeof agent !== 'object' || agent === null) return undefined;
    const { agentId, name } = agent as Record<string, unknown>;
    if (typeof agentId !== 'string' || typeof name !== 'string') return undefined;
    parsed.push({ agentId, name });
  }
  return { principalId, source, agents: parsed };
}
