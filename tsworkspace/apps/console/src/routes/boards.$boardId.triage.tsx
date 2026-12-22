import { createFileRoute } from '@tanstack/react-router';

import { PageHeader } from '@/components/page-header';

export const Route = createFileRoute('/boards/$boardId/triage')({
  component: () => (
    <PageHeader eyebrow="Board" title="Triage" description="This part of the Board is moving into the Console." />
  ),
});
