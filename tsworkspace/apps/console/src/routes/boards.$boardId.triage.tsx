import { createFileRoute, useNavigate } from '@tanstack/react-router';

import { TriageScreen } from '@/features/board/triage/triage-screen';

export const Route = createFileRoute('/boards/$boardId/triage')({ component: TriageRoute });

function TriageRoute() {
  const { boardId } = Route.useParams();
  const navigate = useNavigate();
  return (
    <TriageScreen
      boardId={boardId}
      onOpenIssue={(issueId) => void navigate({ to: '/boards/$boardId/issues/$issueId', params: { boardId, issueId } })}
    />
  );
}
