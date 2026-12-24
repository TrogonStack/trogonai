import { createFileRoute } from '@tanstack/react-router';

import { BoardsScreen } from '@/features/board/boards/boards-screen';

export const Route = createFileRoute('/boards/')({ component: BoardsScreen });
