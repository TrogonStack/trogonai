import { defineConfig } from 'vite';

// The Console server runs its own TypeScript as is, but the scheduler bridge imports the raw-TypeScript proto package
// and a NATS client that the runtime image does not install. This bundle carries both. It stays outside `dist`, which
// is the directory the browser's files come from.
export default defineConfig({
  // `public` belongs to the browser build.
  publicDir: false,
  resolve: { tsconfigPaths: true },
  ssr: { noExternal: true },
  build: {
    ssr: 'src/server/scheduler.ts',
    outDir: 'dist-server',
    emptyOutDir: true,
    target: 'node26',
    rolldownOptions: { output: { entryFileNames: 'scheduler.js', codeSplitting: false } },
  },
});
