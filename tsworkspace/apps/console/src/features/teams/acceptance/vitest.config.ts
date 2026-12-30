import { resolve } from 'node:path';

import { defineConfig } from 'vitest/config';

// The parent check starts the services and then runs this. The ordinary Vitest run never collects
// `.acceptance.ts` files, because they need the stack that task describes in TROGONAI_TEAMS_ACCEPTANCE_STACK.
const stack = process.env.TROGONAI_TEAMS_ACCEPTANCE_STACK;
if (!stack) throw new Error('Run mise run check:console-teams to start the Console and Team host.');

export default defineConfig({
  root: resolve(import.meta.dirname, '../../../..'),
  resolve: { tsconfigPaths: true },
  test: {
    environment: 'jsdom',
    environmentOptions: { jsdom: { url: new URL('/teams', JSON.parse(stack).console).href } },
    setupFiles: ['./src/test/setup.ts'],
    include: ['src/features/teams/acceptance/*.acceptance.ts'],
    testTimeout: 60_000,
    hookTimeout: 60_000,
  },
});
