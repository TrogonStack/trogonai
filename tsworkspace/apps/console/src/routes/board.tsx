import { createFileRoute, redirect } from '@tanstack/react-router';

import { legacyBoardDestination } from '@/features/board/legacy-entry';

// The Board page's entry URL, `/board?board=…&issue=…`, moves to the matching Console route.
export const Route = createFileRoute('/board')({
  beforeLoad: ({ search }) => {
    throw redirect({ ...legacyBoardDestination(search as Record<string, unknown>), replace: true });
  },
});
