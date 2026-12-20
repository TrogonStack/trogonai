import { createFileRoute } from '@tanstack/react-router';

import { TriageScreen } from '@/features/board/triage/triage-screen';

export const Route = createFileRoute('/boards/$boardId/triage')({ component: TriageRoute });

function TriageRoute() {
  const { boardId } = Route.useParams();
  return <TriageScreen boardId={boardId} />;
}
