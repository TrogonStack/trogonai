import {
  AgentVaultAcceptedSchema,
  AgentVaultQueryReplySchema,
  AgentVaultQuerySchema,
  AgentVaultRequestSchema,
} from '@trogonai/proto';

import { agentVaultBridgePath, type BridgeAgent, type BridgeIdentity } from '../features/agent-vault/http/wire';
import {
  bridgeRoute,
  serviceBridge,
  serviceBridgeConfigFromEnv,
  type ServiceBridge,
  type ServiceBridgeConfig,
  type ServiceRequest,
  type SessionLookup,
  type SignedInPerson,
} from './service-bridge';

export {
  natsServiceRequest,
  relaySessionLookup,
  subjectPrincipalToken,
  type ServiceReply,
  type ServiceRequest,
  type SessionLookup,
} from './service-bridge';

/*
 * Relays the console's Agent Vault calls to the service's NATS request/reply
 * endpoints, `agent_vault.{kind}.{id}.AgentVaultService.Execute|Query`. The
 * shared bridge names the caller. The service never returns a secret value.
 */

const MAX_BODY_BYTES = 64 * 1024;

export interface AgentVaultBridgeConfig extends ServiceBridgeConfig {
  readonly agents: readonly BridgeAgent[];
}

/** Reads the bridge's configuration. Returns nothing while the NATS URL is unset, which leaves the bridge off. */
export function agentVaultConfigFromEnv(env: NodeJS.ProcessEnv): AgentVaultBridgeConfig | undefined {
  const config = serviceBridgeConfigFromEnv(env, 'TROGONAI_AGENT_VAULT');
  return config && { ...config, agents: parseAgents(env.TROGONAI_AGENT_VAULT_AGENTS) };
}

function parseAgents(raw: string | undefined): readonly BridgeAgent[] {
  if (raw === undefined || raw.trim() === '') return [];
  const invalid = () =>
    new Error('TROGONAI_AGENT_VAULT_AGENTS must be a JSON array of {"agentId": string, "name": string}');
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw invalid();
  }
  if (!Array.isArray(parsed)) throw invalid();
  return parsed.map((entry): BridgeAgent => {
    if (typeof entry !== 'object' || entry === null) throw invalid();
    const { agentId, name } = entry as Record<string, unknown>;
    if (typeof agentId !== 'string' || agentId === '' || typeof name !== 'string') throw invalid();
    return { agentId, name };
  });
}

const subjectFor = (method: 'Execute' | 'Query') => (person: SignedInPerson) =>
  `agent_vault.person.${person.subject}.AgentVaultService.${method}`;

/** Connect-style middleware for `/__console/agent-vault`. */
export function agentVaultBridge(
  config: AgentVaultBridgeConfig | undefined,
  service?: ServiceRequest,
  lookup?: SessionLookup,
): ServiceBridge {
  return serviceBridge({
    path: agentVaultBridgePath,
    config,
    connectionName: 'trogonai-console-agent-vault',
    maxBodyBytes: MAX_BODY_BYTES,
    wording: {
      service: 'The Agent Vault service',
      signedOut: 'Sign in to use the Agent Vault.',
      unconfigured: 'The Agent Vault service is not configured.',
      invalidRequest: 'The request is not a valid Agent Vault message.',
    },
    identity: ({ principalId, source }, { agents }): BridgeIdentity => ({ principalId, source, agents }),
    routes: {
      '/execute': bridgeRoute({
        subject: subjectFor('Execute'),
        input: AgentVaultRequestSchema,
        output: AgentVaultAcceptedSchema,
      }),
      '/query': bridgeRoute({
        subject: subjectFor('Query'),
        input: AgentVaultQuerySchema,
        output: AgentVaultQueryReplySchema,
      }),
    },
    service,
    lookup,
  });
}
