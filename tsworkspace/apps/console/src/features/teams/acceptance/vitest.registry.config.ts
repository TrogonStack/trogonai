import { resolve } from 'node:path';

import { defineConfig } from 'vitest/config';

// The signed registry review check starts the Team host socket and then runs this.
// The ordinary Vitest run never collects `.live.tsx` files.
if (!process.env.TROGONAI_TEAM_REVIEW_SOCKET)
  throw new Error('Run the signed registry review panel check to start the Team host socket.');

export default defineConfig({
  root: resolve(import.meta.dirname, '../../../..'),
  resolve: { tsconfigPaths: true },
  test: {
    environment: 'jsdom',
    environmentOptions: { jsdom: { url: 'https://console.example/teams' } },
    setupFiles: ['./src/test/setup.ts'],
    include: ['src/features/teams/acceptance/registry-review.live.tsx'],
    // Leave time for process startup within the parent's 25-second limit.
    testTimeout: 20_000,
    hookTimeout: 20_000,
  },
});
