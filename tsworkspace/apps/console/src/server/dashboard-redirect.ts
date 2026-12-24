import type { RequestListener } from 'node:http';

import { dashboardFeature } from '../lib/dashboard-features.ts';
import { loadDashboardFeatures } from './dashboard-features.ts';

// Vite has no OIDC backend. Never serve a second copy of the app or its modules.
export function dashboardRedirect(
  port = '8444',
  configuredOrigin?: string,
  features = loadDashboardFeatures(),
): RequestListener {
  if (!/^[1-9]\d{3,4}$/.test(port) || Number(port) < 1024 || Number(port) > 65535)
    throw new Error('Invalid local Console port');
  const origin = configuredOrigin || 'https://localhost:' + port;
  const target = new URL(origin);
  if (target.protocol !== 'https:' || (origin !== target.origin && origin !== target.origin + '/'))
    throw new Error('Expected an HTTPS Console origin');
  return (req, res) => {
    res.setHeader('Cache-Control', 'no-store');
    res.setHeader('Referrer-Policy', 'no-referrer');
    const path = req.url?.split('?', 1)[0] ?? '';
    const first = features.has('gateway') ? '/gateway' : '/provider-settings';
    const destination = path === '/' || path === '/index.html' ? first : path;
    const feature = dashboardFeature(destination);
    if ((req.method !== 'GET' && req.method !== 'HEAD') || !feature || !features.has(feature))
      return res.writeHead(404).end();
    res.writeHead(303, { Location: target.origin + destination }).end();
  };
}
