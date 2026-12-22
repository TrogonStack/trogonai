import { createFileRoute, useRouter } from '@tanstack/react-router';

import { InsightsScreen } from '@/features/board/insights/insights-screen';

export const Route = createFileRoute('/boards/$boardId/insights')({ component: InsightsRoute });

function InsightsRoute() {
  const { boardId } = Route.useParams();
  const router = useRouter();
  // Issue detail belongs to the issues slice; push its path on the history.
  const openIssue = (issueId: string) =>
    router.history.push(`/boards/${encodeURIComponent(boardId)}/issues/${encodeURIComponent(issueId)}`);
  return <InsightsScreen boardId={boardId} onOpenIssue={openIssue} />;
}
