import { readdirSync, realpathSync } from 'node:fs';
import { dirname, sep } from 'node:path';

import tailwindcss from '@tailwindcss/vite';
import { devtools } from '@tanstack/devtools-vite';
import { tanstackRouter } from '@tanstack/router-plugin/vite';
import viteReact from '@vitejs/plugin-react';
import { configDefaults, defineConfig } from 'vitest/config';

import { dashboardRedirect } from './src/server/dashboard-redirect.ts';

// Vite and Node must load dependencies through the same canonical tree.
const bazelRoot = process.env.VITE_BAZEL_RUNFILES === '1' ? dirname(realpathSync('vite.config.ts')) : undefined;

// Vitest reads each entry as a glob, so a declared name must only ever match itself.
const literalPattern = (file: string) =>
  file
    .split(sep)
    .join('/')
    .replace(/[*?[\]{}()!+@|\\#]/g, '\\$&');

// The canonical output tree keeps test files that later changes deleted, while the
// working directory holds only this test's declared inputs.
const declaredTests = bazelRoot
  ? readdirSync('src', { recursive: true, encoding: 'utf8' })
      .filter((file) => /\.(test|spec)\.[cm]?[jt]sx?$/.test(file))
      .map((file) => literalPattern(`src/${file}`))
  : undefined;

// Bazel's declared dependencies can resolve outside the Vite root through runfiles symlinks.
const allowOutsideRoot = process.env.VITE_ALLOW_OUTSIDE_ROOT === '1';

// Split route chunks load on first navigation, so under Vitest that load lands inside a test's clock.
const autoCodeSplitting = process.env.VITEST === undefined;

const config = defineConfig({
  root: bazelRoot,
  resolve: { tsconfigPaths: true },
  build: { manifest: true },
  server: { fs: { strict: !allowOutsideRoot }, ws: false },
  plugins: [
    !process.env.VITEST && {
      name: 'signed-in-console',
      enforce: 'pre',
      configureServer(server) {
        server.middlewares.use(
          dashboardRedirect(process.env.TROGONAI_LOCAL_CONSOLE_PORT, server.config.env.VITE_PROVIDER_CONSOLE_ORIGIN),
        );
      },
      configurePreviewServer(server) {
        server.middlewares.use(
          dashboardRedirect(process.env.TROGONAI_LOCAL_CONSOLE_PORT, server.config.env.VITE_PROVIDER_CONSOLE_ORIGIN),
        );
      },
    },
    {
      // Loaded on first use: the bridge imports the raw-TypeScript proto package, which the config loader cannot.
      name: 'local-agent-vault',
      configureServer(server) {
        type Bridge = ReturnType<typeof import('./src/server/agent-vault.ts').agentVaultBridge>;
        let bridge: Promise<Bridge> | undefined;
        server.httpServer?.once('close', () => void bridge?.then((loaded) => loaded.close()));
        server.middlewares.use((req, res, next) => {
          if (!req.url?.startsWith('/__console/agent-vault')) return next();
          bridge ??= server.ssrLoadModule('/src/server/agent-vault.ts').then((module) => {
            const { agentVaultBridge, agentVaultConfigFromEnv } =
              module as typeof import('./src/server/agent-vault.ts');
            return agentVaultBridge(agentVaultConfigFromEnv(process.env));
          });
          bridge.then((loaded) => loaded.middleware(req, res, next), next);
        });
      },
    },
    devtools(),
    tailwindcss(),
    tanstackRouter({ target: 'react', autoCodeSplitting }),
    viteReact(),
  ],
  test: {
    environment: 'jsdom',
    include: declaredTests ?? configDefaults.include,
    setupFiles: ['./src/test/setup.ts'],
    testTimeout: 20_000,
    // The output tree also contains Bazel's generated mirror of this test's inputs.
    exclude: [...configDefaults.exclude, ...(bazelRoot ? ['**/*.runfiles/**'] : [])],
  },
});

export default config;
