import { createFileRoute } from '@tanstack/react-router';

import { PageHeader } from '@/components/page-header';

export const Route = createFileRoute('/boards/$boardId/channels')({
  component: () => (
    <PageHeader eyebrow="Board" title="Channels" description="This part of the Board is moving into the Console." />
  ),
});
