import { createFileRoute } from '@tanstack/react-router';

import { PageHeader } from '@/components/page-header';

export const Route = createFileRoute('/boards/$boardId/automation')({
  component: () => (
    <PageHeader eyebrow="Board" title="Automation" description="This part of the Board is moving into the Console." />
  ),
});
