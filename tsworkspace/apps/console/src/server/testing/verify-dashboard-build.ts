// Run against the actual Vite manifest in check:provider-console. A static import
// of a disabled panel can otherwise make the panel part of a shared entry.
import assert from 'node:assert/strict';
import { once } from 'node:events';
import { readdirSync, readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';

import type { DashboardFeature } from '../../lib/dashboard-features.ts';
import { boardGateway } from '../board-gateway.ts';
import { loadDashboardFeatures } from '../dashboard-features.ts';
import { providerConsole } from '../provider-console.ts';

const dist = process.env.TROGONAI_CONSOLE_TEST_DIST;
assert(dist);
const manifest = JSON.parse(readFileSync(join(dist, '.vite/manifest.json'), 'utf8'));
const optional: DashboardFeature[] = ['gateway', 'setup', 'worker-access', 'request-history', 'sample-dashboard'];
const assets: Record<string, DashboardFeature> = {
  'src/features/provider-settings/provider-settings.tsx': 'provider-settings',
  'src/features/gateway-dashboard/gateway-dashboard.tsx': 'gateway',
  'src/features/gateway-dashboard/account-launcher.tsx': 'setup',
  'src/features/provider-settings/worker-access.tsx': 'worker-access',
  'src/features/provider-settings/event-ledger.tsx': 'request-history',
  'src/features/provider-settings/request-traces.tsx': 'request-history',
  'src/board-console.tsx': 'board',
  'src/demo.tsx': 'sample-dashboard',
};
for (const key of Object.keys(manifest)) {
  if (key.startsWith('src/routes/boards')) assets[key] = 'board';
  else if (key.startsWith('src/routes/workflows')) assets[key] = 'workflows';
  else if (key.startsWith('src/routes/')) assets[key] = 'sample-dashboard';
}
for (const feature of ['board', 'sample-dashboard'])
  assert(
    Object.entries(assets).some(([key, owner]) => owner === feature && key.startsWith('src/routes/')),
    'The build has no split pages for ' + feature,
  );

// Request only names listed on disk, so manifest contents never choose a request target.
const built = readdirSync(dist, { recursive: true, encoding: 'utf8' });
const chunks = Object.entries(assets).map(([key, feature]) => {
  const file = built.find((name) => name === manifest[key].file);
  assert(file, key + ' has no built chunk');
  return { key, feature, file };
});

assert(
  chunks.some(({ feature }) => feature === 'workflows'),
  'Missing Workflows route chunk',
);
// The packaged server must be able to load its configuration before any deployment overrides.
loadDashboardFeatures();
const cases = [new Set<DashboardFeature>(), new Set<DashboardFeature>(['provider-settings', 'board'])];
for (let mask = 0; mask < 2 ** optional.length; ++mask) {
  cases.push(new Set<DashboardFeature>(['provider-settings', ...optional.filter((_, index) => mask & (1 << index))]));
}
for (const features of cases) {
  const server = createServer().listen(0, '127.0.0.1');
  try {
    await once(server, 'listening');
    const address = server.address();
    assert(address && typeof address === 'object');
    const host = '127.0.0.1:' + address.port;
    const board = features.has('board')
      ? boardGateway({
          upstream: new URL('http://127.0.0.1:1'),
          credentials: 'dev-token',
          devToken: 'trogonai-dashboard-check-token',
          sameOrigin: () => true,
        })
      : undefined;
    server.on(
      'request',
      providerConsole({
        dist,
        origin: 'https://' + host,
        gateway: '172.16.0.1',
        features,
        board,
        boardConfigured: board !== undefined,
        localOAuth: {
          session: async () => ({ status: 204, seconds: '300' }),
          handle: () => assert.fail('Unexpected account operation'),
        },
      }),
    );
    for (const { key, feature, file } of chunks) {
      const reply = await fetch('http://' + host + '/' + file, { redirect: 'error' });
      await reply.body?.cancel();
      assert.equal(reply.status, features.has(feature) ? 200 : 404, key + ' with ' + [...features].join(','));
    }
  } finally {
    server.closeAllConnections();
    server.close();
  }
}
// Hosted routes must resolve to protected chunks even when no other module is installed.
const hosted = createServer().listen(0, '127.0.0.1');
try {
  await once(hosted, 'listening');
  const address = hosted.address();
  assert(address && typeof address === 'object');
  const host = '127.0.0.1:' + address.port;
  hosted.on(
    'request',
    providerConsole({
      dist,
      origin: 'https://' + host,
      features: new Set(['workflows']),
      authMode: 'trusted-proxy',
      relayPort: address.port === 8316 ? 8317 : 8316,
      workflowUpstream: 'http://127.0.0.1:1',
    }),
  );
  for (const { key, feature, file } of chunks) {
    const reply = await fetch('http://' + host + '/' + file, { redirect: 'error' });
    await reply.body?.cancel();
    assert.equal(reply.status, feature === 'workflows' || key === 'src/board-console.tsx' ? 401 : 404, key);
  }
} finally {
  hosted.closeAllConnections();
  hosted.close();
}
console.log('Verified production dashboard chunks across all Console feature combinations.');
