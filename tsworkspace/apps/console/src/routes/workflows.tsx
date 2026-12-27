import { createFileRoute } from '@tanstack/react-router';

import { WorkflowGate } from '@/features/workflows/gate';

export const Route = createFileRoute('/workflows')({ component: WorkflowGate });
