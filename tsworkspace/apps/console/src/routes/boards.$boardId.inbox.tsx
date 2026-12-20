import { createFileRoute } from '@tanstack/react-router';

import { InboxScreen } from '@/features/board/inbox/inbox-screen';
import { useInboxNavigation } from '@/features/board/inbox/navigation';

export const Route = createFileRoute('/boards/$boardId/inbox')({ component: InboxRoute });

function InboxRoute() {
  const { boardId } = Route.useParams();
  return <InboxScreen boardId={boardId} navigation={useInboxNavigation(boardId)} />;
}
