import { readdirSync, realpathSync } from 'node:fs';
import { dirname, sep } from 'node:path';

import tailwindcss from '@tailwindcss/vite';
import { devtools } from '@tanstack/devtools-vite';
import { tanstackRouter } from '@tanstack/router-plugin/vite';
import viteReact from '@vitejs/plugin-react';
import type { Plugin, ViteDevServer } from 'vite';
import { configDefaults, defineConfig } from 'vitest/config';

import { dashboardRedirect } from './src/server/dashboard-redirect.ts';
import type { ServiceBridge } from './src/server/service-bridge.ts';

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

// Loaded on first use: a bridge imports the raw-TypeScript proto package, which the config loader cannot.
const lazyServiceBridge = (
  name: string,
  path: string,
  load: (server: ViteDevServer) => Promise<ServiceBridge>,
): Plugin => ({
  name,
  configureServer(server) {
    let bridge: Promise<ServiceBridge> | undefined;
    server.httpServer?.once(
      'close',
      () =>
        void bridge?.then(
          (loaded) => loaded.close(),
          () => undefined,
        ),
    );
    server.middlewares.use((req, res, next) => {
      if (!req.url?.startsWith(path)) return next();
      bridge ??= load(server);
      bridge.then((loaded) => loaded.middleware(req, res, next), next);
    });
  },
});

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
    lazyServiceBridge('local-agent-vault', '/__console/agent-vault', async (server) => {
      const module = await server.ssrLoadModule('/src/server/agent-vault.ts');
      const { agentVaultBridge, agentVaultConfigFromEnv } = module as typeof import('./src/server/agent-vault.ts');
      return agentVaultBridge(agentVaultConfigFromEnv(process.env));
    }),
    lazyServiceBridge('local-scheduler', '/__console/scheduler', async (server) => {
      const module = await server.ssrLoadModule('/src/server/scheduler.ts');
      const { schedulerBridge, schedulerConfigFromEnv } = module as typeof import('./src/server/scheduler.ts');
      return schedulerBridge(schedulerConfigFromEnv(process.env));
    }),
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
