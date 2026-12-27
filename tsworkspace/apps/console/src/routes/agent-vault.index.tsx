import { createFileRoute } from '@tanstack/react-router';

import { AgentVaultScreen } from '@/screens/agent-vault-screen';

export const Route = createFileRoute('/agent-vault/')({ component: AgentVaultScreen });
