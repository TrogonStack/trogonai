import { createFileRoute } from '@tanstack/react-router';

import { AgentsScreen } from '@/features/board/agents/agents-screen';

export const Route = createFileRoute('/boards/$boardId/agents')({ component: AgentsRoute });

function AgentsRoute() {
  const { boardId } = Route.useParams();
  return <AgentsScreen key={boardId} boardId={boardId} />;
}
