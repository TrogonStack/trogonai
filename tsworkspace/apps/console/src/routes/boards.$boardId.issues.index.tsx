import { createFileRoute } from '@tanstack/react-router';

import { IssueList } from '@/features/board/issues/issue-list';

export const Route = createFileRoute('/boards/$boardId/issues/')({ component: IssuesRoute });

function IssuesRoute() {
  const { boardId } = Route.useParams();
  return <IssueList boardId={boardId} />;
}
