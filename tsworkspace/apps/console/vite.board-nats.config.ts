import { defineConfig } from 'vite';

// The Node gateway and generated descriptors stay outside the public dashboard assets.
export default defineConfig({
  publicDir: false,
  ssr: { noExternal: true },
  build: {
    ssr: 'src/server/board-nats.ts',
    outDir: 'server/dist',
    target: 'node26',
  },
});
