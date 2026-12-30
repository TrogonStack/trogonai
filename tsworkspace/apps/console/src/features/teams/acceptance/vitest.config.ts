import { resolve } from 'node:path';

import { defineConfig } from 'vitest/config';

// The parent check starts the services and then runs this. The ordinary Vitest run never collects
// `.acceptance.ts` files, because they need the stack that task describes in TROGONAI_TEAMS_ACCEPTANCE_STACK.
export default defineConfig({
  root: resolve(import.meta.dirname, '../../../..'),
  resolve: { tsconfigPaths: true },
  test: {
    environment: 'node',
    include: ['src/features/teams/acceptance/*.acceptance.ts'],
    testTimeout: 60_000,
    hookTimeout: 60_000,
  },
});
