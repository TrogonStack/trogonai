import { createFileRoute } from '@tanstack/react-router';

import { AgentVaultItemScreen } from '@/screens/agent-vault-item-screen';

export const Route = createFileRoute('/agent-vault/items/$itemId')({ component: ItemRoute });

function ItemRoute() {
  const { itemId } = Route.useParams();
  return <AgentVaultItemScreen itemId={itemId} />;
}
