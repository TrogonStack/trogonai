import { resolve } from 'node:path';

import { defineConfig } from 'vitest/config';

// `mise run check:console-board` starts the services and then runs this. The ordinary Vitest run never collects
// `.acceptance.ts` files, because they need the stack that task describes in TROGONAI_BOARD_ACCEPTANCE_STACK.
export default defineConfig({
  root: resolve(import.meta.dirname, '../../../..'),
  resolve: { tsconfigPaths: true },
  test: {
    environment: 'node',
    include: ['src/features/board/acceptance/*.acceptance.ts'],
    testTimeout: 60_000,
    hookTimeout: 60_000,
  },
});
