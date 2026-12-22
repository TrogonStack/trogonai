import { createFileRoute } from '@tanstack/react-router';

import { PageHeader } from '@/components/page-header';

export const Route = createFileRoute('/boards/$boardId/insights')({
  component: () => (
    <PageHeader eyebrow="Board" title="Insights" description="This part of the Board is moving into the Console." />
  ),
});
