import type { AgentVaultClients } from '../client';
import { createHttpAgentVaultClients } from './http-client';

export { createHttpAgentVaultClients, HttpAgentVaultClient } from './http-client';

/**
 * `service` talks to the Rust Agent Vault service through the console's
 * bridge; anything else keeps the in-memory demo backend.
 */
export function selectAgentVaultClients(mode: string | undefined, fake: AgentVaultClients): AgentVaultClients {
  return mode === 'service' ? createHttpAgentVaultClients() : fake;
}
