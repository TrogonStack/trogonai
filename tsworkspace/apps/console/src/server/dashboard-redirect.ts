import type { RequestListener } from 'node:http';

import { isDashboardPath } from '../lib/dashboard-path.ts';

// Vite has no OIDC backend. Never serve a second copy of the app or its modules.
export function dashboardRedirect(port = '8444', configuredOrigin?: string): RequestListener {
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
    const settings = path === '/provider-settings' || path === '/provider-settings/';
    const destination = path === '/' || path === '/index.html' ? '/gateway' : path;
    if ((req.method !== 'GET' && req.method !== 'HEAD') || (!settings && !isDashboardPath(destination)))
      return res.writeHead(404).end();
    res.writeHead(303, { Location: target.origin + destination }).end();
  };
}
