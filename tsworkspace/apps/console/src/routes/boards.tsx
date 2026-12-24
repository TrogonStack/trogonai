import { Outlet, createFileRoute } from '@tanstack/react-router';

import { BoardGate } from '@/features/board/gate';

export const Route = createFileRoute('/boards')({
  component: () => (
    <BoardGate>
      <Outlet />
    </BoardGate>
  ),
});
