import type { BridgeIdentitySource } from '@/lib/service-bridge';

export { parseBridgeError, protobufContentType, rpcCode, type BridgeError } from '@/lib/service-bridge';

/* What the browser and the console's Agent Vault bridge agree on, beyond what every service bridge shares. */

export const agentVaultBridgePath = '/__console/agent-vault';

export interface BridgeAgent {
  readonly agentId: string;
  readonly name: string;
}

/** Who the bridge acts as and the agents a grant can name. */
export interface BridgeIdentity {
  readonly principalId: string;
  readonly source: BridgeIdentitySource;
  readonly agents: readonly BridgeAgent[];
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
