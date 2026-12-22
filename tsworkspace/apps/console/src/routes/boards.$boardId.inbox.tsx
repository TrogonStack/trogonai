import { createFileRoute } from '@tanstack/react-router';

import { PageHeader } from '@/components/page-header';

export const Route = createFileRoute('/boards/$boardId/inbox')({
  component: () => (
    <PageHeader eyebrow="Board" title="Inbox" description="This part of the Board is moving into the Console." />
  ),
});
