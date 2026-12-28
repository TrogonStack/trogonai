import { act, fireEvent, screen, within } from '@testing-library/react';
import ReactDOM from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { capabilities } from '@/test/dashboard-capabilities';
import { populateNatsAdministrationInventory } from '@/features/nats-administration/fake';

const { loadBackend, createFakeBackend, loadOptional, natsClient } = vi.hoisted(() => ({
  loadBackend: vi.fn(),
  loadOptional: vi.fn(),
  createFakeBackend: vi.fn(),
  natsClient: { loadInventory: vi.fn() },
}));
vi.mock(import('./fake-backend'), async (importOriginal) => {
  loadBackend();
  const backend = await importOriginal();
  return { ...backend, createFakeBackend: createFakeBackend.mockImplementation(backend.createFakeBackend) };
});

vi.mock(import('./features/provider-settings/event-ledger'), async (importOriginal) => {
  loadOptional('ledger');
  return importOriginal();
});
vi.mock(import('./features/provider-settings/request-traces'), async (importOriginal) => {
  loadOptional('traces');
  return importOriginal();
});
vi.mock(import('./features/provider-settings/worker-access'), async (importOriginal) => {
  loadOptional('workers');
  return importOriginal();
});

vi.mock(import('./features/nats-administration/client'), () => ({
  createNatsAdministrationClient: () => natsClient,
}));

const local = ['trogonai-local-oauth', 'openrouter'];
const signIn = ['trogonai-console-sign-in', 'required'];
const proxy = ['trogonai-console-sign-in', 'trusted-proxy'];
const relay = ['trogonai-provider-backend', 'relay'];
const signedIn = () => new Response(null, { status: 204, headers: { 'x-trogonai-session-seconds': '3600' } });

function configure(...markers: string[][]) {
  for (const [name, content] of markers) {
    document.head.append(Object.assign(document.createElement('meta'), { name, content }));
  }
}

function compose() {
  configure(local, signIn);
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal('fetch', request);
  return request;
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
  vi.clearAllMocks();
  document.head.querySelectorAll('meta[name^="trogonai-"]').forEach((marker) => marker.remove());
  sessionStorage.clear();
  vi.doUnmock('./lib/console-mode');
  vi.resetModules();
  window.history.replaceState(null, '', '/');
});

async function openConsole(path: string, verify: () => Promise<void>) {
  window.history.replaceState(null, '', path);
  const element = document.createElement('div');
  element.id = 'app';
  document.body.appendChild(element);
  const mount = vi.spyOn(ReactDOM, 'createRoot');
  try {
    await act(async () => {
      await import('./main');
    });
    await act(async () => {
      await vi.dynamicImportSettled();
    });
    await verify();
  } finally {
    const root = mount.mock.results[0];
    if (root?.type === 'return') act(() => root.value.unmount());
    mount.mockRestore();
    element.remove();
  }
}

it('only loads the hosted settings directory during a verified relay session', async () => {
  configure(relay, signIn);
  const request = vi.fn().mockResolvedValueOnce(new Response(null, { status: 401 }));
  vi.stubGlobal('fetch', request);
  await openConsole('/provider-settings?view=personal', async () => {
    expect(await screen.findByRole('button', { name: 'Sign in' })).toBeVisible();
    expect(screen.queryByRole('textbox', { name: 'Project ID' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Sign out' })).toBeNull();
    expect(request.mock.calls.map(([path]) => path)).toEqual(['/auth/session']);
    expect(loadBackend).not.toHaveBeenCalled();
  });
});

it('opens the live directory independently of the demo and all query parameters', async () => {
  configure(relay, signIn);
  const { stubProviderFetch } = await import('./features/provider-settings/test-support');
  stubProviderFetch(vi.fn().mockResolvedValueOnce(signedIn()).mockResolvedValueOnce(capabilities()));
  await openConsole('/provider-settings?project=other&demo=true&return_to=https://other.test', async () => {
    expect(await screen.findByRole('heading', { name: 'Provider settings' })).toBeInTheDocument();
    expect(await screen.findByRole('textbox', { name: 'Project ID' })).toHaveValue('');
    const switchAccount = screen.getByRole('button', { name: 'Switch account' });
    expect(switchAccount).toBeEnabled();
    expect(switchAccount.closest('form')).toHaveAttribute('action', '/auth/login');
    expect(switchAccount.closest('form')).toHaveAttribute('method', 'post');
    expect(screen.queryByRole('link', { name: /Dashboard/ })).not.toBeInTheDocument();
    expect(createFakeBackend).not.toHaveBeenCalled();
  });
});

it('checks the ingress session without starting a direct login in trusted proxy mode', async () => {
  configure(relay, proxy);
  const { proxyAuthConfig, proxyIdentity } = await import('./features/provider-settings/test-support');
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(proxyAuthConfig))
    .mockResolvedValueOnce(Response.json(proxyIdentity()))
    .mockResolvedValueOnce(capabilities());
  vi.stubGlobal('fetch', request);
  await openConsole('/provider-settings', async () => {
    expect(await screen.findByText('Console Viewer')).toBeVisible();
    expect(screen.getByRole('textbox', { name: 'Project ID' })).toBeEnabled();
    expect(document.querySelector('form[action="/auth/login"]')).toBeNull();
    expect(request.mock.calls.map(([path, init]) => [path, init?.method ?? 'GET'])).toEqual([
      ['/.well-known/trogonai-authentication', 'GET'],
      ['/auth/session', 'GET'],
      ['/api/capabilities', 'GET'],
    ]);
    expect(loadBackend).not.toHaveBeenCalled();
  });
});

it('rejects a direct login configuration on a trusted proxy page', async () => {
  configure(relay, proxy);
  const { stubProviderFetch } = await import('./features/provider-settings/test-support');
  const request = vi.fn();
  stubProviderFetch(request);
  await openConsole('/provider-settings?view=personal', async () => {
    expect(await screen.findByRole('alert')).toHaveTextContent(/authentication configuration is unavailable/i);
    expect(document.querySelector('form[action="/auth/login"]')).toBeNull();
    expect(request).not.toHaveBeenCalled();
  });
});

it.each([
  ['/provider-settings', []],
  ['/provider-settings', [local, proxy]],
  ['/provider-settings', [relay, proxy, signIn]],
  ['/provider-settings', [relay, proxy, ['trogonai-worker-access', 'enabled']]],
  ['/projects', [relay, proxy]],
  ['/provider-settings', [local]],
  ['/provider-settings', [signIn]],
  ['/provider-settings', [relay]],
  ['/provider-settings', [local, signIn, relay]],
  ['/provider-settings', [local, signIn, ['trogonai-console-sign-in', 'disabled']]],
  ['/projects', []],
  ['/projects', [relay]],
  ['/gateway', [local]],
  ['/setup', [signIn]],
  ['/unknown', [local, signIn]],
] as const)('rejects an unconfigured or conflicting entry %s %#', async (path, markers) => {
  configure(...markers.map((entry) => [...entry]));
  const request = vi.fn();
  vi.stubGlobal('fetch', request);
  await openConsole(path, async () => {
    expect(screen.getByRole('alert')).toHaveTextContent(/not configured/);
    expect(request).not.toHaveBeenCalled();
    expect(loadBackend).not.toHaveBeenCalled();
    expect(screen.queryByRole('button')).toBeNull();
  });
});

it.each(['/projects', '/providers', '/teams', '/keys/backends/new', '/gateway', '/setup', '/provider-settings/'])(
  'shows only the sign-in screen at %s without a Console session',
  async (path) => {
    const request = compose().mockResolvedValueOnce(new Response(null, { status: 401 }));
    await openConsole(path, async () => {
      expect(await screen.findByRole('button', { name: 'Sign in' })).toBeVisible();
      expect(screen.queryByRole('navigation')).toBeNull();
      expect(screen.queryByRole('link')).toBeNull();
      expect(loadBackend).not.toHaveBeenCalled();
      expect(request.mock.calls.map(([url]) => url)).toEqual(['/auth/session']);
    });
  },
);

it('loads sample data only after sign-in and discards it on session loss or feature withdrawal', async () => {
  let resolve!: (response: Response) => void;
  const request = compose().mockReturnValueOnce(
    new Promise<Response>((done) => {
      resolve = done;
    }),
  );
  await openConsole('/projects', async () => {
    expect(screen.getByRole('status')).toHaveTextContent(/checking your Console session/i);
    expect(loadBackend).not.toHaveBeenCalled();
    request.mockResolvedValueOnce(capabilities('sample-dashboard', 'gateway'));
    await act(async () => resolve(signedIn()));
    await act(async () => {
      await vi.dynamicImportSettled();
    });
    expect(await screen.findByText('Sample data')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Provider settings' })).toHaveAttribute(
      'href',
      '/provider-settings?view=personal',
    );
    expect(screen.getByRole('link', { name: 'Gateway dashboard' })).toHaveAttribute('href', '/gateway');
    expect(createFakeBackend).toHaveBeenCalledTimes(1);
    const { QueryClient } = await import('@tanstack/react-query');
    const clear = vi.spyOn(QueryClient.prototype, 'clear');
    request.mockResolvedValueOnce(new Response(null, { status: 503 }));
    fireEvent.focus(window);
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not verify/i);
    expect(screen.queryByRole('navigation')).toBeNull();
    expect(screen.queryByText('Sample data')).toBeNull();
    expect(clear).toHaveBeenCalledTimes(1);
    request.mockResolvedValueOnce(signedIn()).mockResolvedValueOnce(capabilities('sample-dashboard'));
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('Sample data')).toBeVisible();
    expect(createFakeBackend).toHaveBeenCalledTimes(2);
    expect(createFakeBackend.mock.results[0].value).not.toBe(createFakeBackend.mock.results[1].value);
    expect(screen.queryByRole('link', { name: 'Gateway dashboard' })).toBeNull();
    request.mockResolvedValueOnce(signedIn()).mockResolvedValueOnce(capabilities());
    fireEvent.focus(window);
    expect(await screen.findByRole('alert')).toHaveTextContent('This page is unavailable');
    expect(screen.queryByRole('navigation')).toBeNull();
    expect(clear).toHaveBeenCalledTimes(2);
    request.mockResolvedValueOnce(new Response(null, { status: 204 }));
    fireEvent.click(screen.getByRole('button', { name: 'Sign out' }));
    expect(screen.queryByRole('navigation')).toBeNull();
    expect(await screen.findByRole('button', { name: 'Sign in' })).toBeVisible();
    expect(clear).toHaveBeenCalledTimes(2);
    expect(clear.mock.instances[0]).not.toBe(clear.mock.instances[1]);
    expect(request.mock.calls.map(([url]) => url)).toEqual([
      '/auth/session',
      '/api/capabilities',
      '/auth/session',
      '/auth/session',
      '/api/capabilities',
      '/auth/session',
      '/api/capabilities',
      '/auth/logout',
    ]);
  });
});

it('opens local provider settings with a link back to the authenticated dashboard', async () => {
  const request = compose()
    .mockResolvedValueOnce(signedIn())
    .mockResolvedValueOnce(capabilities('gateway', 'sample-dashboard'))
    .mockResolvedValueOnce(new Response(null, { status: 503 }));
  await openConsole('/provider-settings?view=personal', async () => {
    expect(await screen.findByRole('link', { name: 'Dashboard (sample data)' })).toHaveAttribute('href', '/projects');
    expect(screen.getByRole('button', { name: 'Sign out' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Gateway dashboard' })).toHaveAttribute('href', '/gateway');
    expect(request.mock.calls.map(([url]) => url)).toEqual([
      '/auth/session',
      '/api/capabilities',
      '/auth/chatgpt/status',
    ]);
    expect(createFakeBackend).not.toHaveBeenCalled();
  });
});

it('opens the local dashboard with direct links to the Compose Console', async () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', '');
  compose()
    .mockResolvedValueOnce(signedIn())
    .mockResolvedValueOnce(capabilities('gateway', 'setup', 'sample-dashboard'))
    .mockResolvedValueOnce(Response.json({ port: 8319, status: 'unreachable' }));
  await openConsole('/gateway?demo=true&port=9999', async () => {
    expect(await screen.findByRole('heading', { name: 'LLM Gateway' })).toBeVisible();
    expect(await screen.findByText('http://127.0.0.1:8319')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Provider settings' })).toHaveAttribute('href', '/provider-settings');
    expect(screen.getByRole('link', { name: 'Console setup and other deployments' })).toHaveAttribute('href', '/setup');
    expect(screen.getByRole('link', { name: 'Connect account' })).toHaveAttribute(
      'href',
      '/provider-settings?view=personal',
    );
    expect(screen.getByRole('link', { name: /sample data/ })).toHaveAttribute('href', '/providers');
    expect(createFakeBackend).not.toHaveBeenCalled();
  });
});

it('opens personal OAuth at the configured Console without forwarding local query parameters', async () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', 'https://localhost:8443');
  compose().mockResolvedValueOnce(signedIn()).mockResolvedValueOnce(capabilities('setup', 'gateway'));
  await openConsole('/setup?origin=https://other.test&view=personal', async () => {
    const connect = await screen.findByRole('link', { name: 'Connect account' });
    expect(connect).toHaveAttribute('href', 'https://localhost:8443/provider-settings?view=personal');
    expect(connect).toHaveAttribute('referrerpolicy', 'no-referrer');
    expect(screen.getByRole('link', { name: 'Project credentials' })).toHaveAttribute(
      'href',
      'https://localhost:8443/provider-settings',
    );
    expect(createFakeBackend).not.toHaveBeenCalled();
  });
});

it('links to local settings without trusting a query-supplied Console address', async () => {
  vi.stubEnv('VITE_PROVIDER_CONSOLE_ORIGIN', '');
  const request = compose().mockResolvedValueOnce(signedIn()).mockResolvedValueOnce(capabilities('setup', 'gateway'));
  await openConsole('/setup?origin=https://other.test', async () => {
    expect(await screen.findByRole('heading', { name: 'Connect a provider account' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Dashboard' })).toHaveAttribute('href', '/gateway');
    expect(screen.getByRole('link', { name: 'local Provider Settings' })).toHaveAttribute(
      'href',
      '/provider-settings?view=personal',
    );
    expect(document.querySelector('a[href^="https://other.test"]')).toBeNull();
    expect(screen.queryByRole('link', { name: 'Connect account' })).not.toBeInTheDocument();
    expect(request.mock.calls.map(([url]) => url)).toEqual(['/auth/session', '/api/capabilities']);
    expect(createFakeBackend).not.toHaveBeenCalled();
  });
});
it.each(['/projects/project-1', '/providers', '/keys/backends/new', '/gateway', '/setup'])(
  'does not load a disabled route or issue its requests at %s',
  async (path) => {
    const request = compose().mockResolvedValueOnce(signedIn()).mockResolvedValueOnce(capabilities());
    await openConsole(path + '?demo=true', async () => {
      expect(await screen.findByRole('alert')).toHaveTextContent('This page is unavailable');
      expect(screen.queryByRole('navigation')).toBeNull();
      expect(loadBackend).not.toHaveBeenCalled();
      expect(loadOptional).not.toHaveBeenCalled();
      expect(request.mock.calls.map(([url]) => url)).toEqual(['/auth/session', '/api/capabilities']);
      expect(request.mock.calls[1][1]).toMatchObject({
        cache: 'no-store',
        credentials: 'same-origin',
        mode: 'same-origin',
        redirect: 'error',
      });
    });
  },
);

it.each([
  () => new Response(null, { status: 503 }),
  () => Response.json({ kind: 'DashboardFeatures', spec: { enabled: [] } }),
  () => Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['board'] } }),
  () => Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['provider-settings', 'unexpected'] } }),
  () => Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['provider-settings', 'provider-settings'] } }),
])('does not load accounts if capability discovery failed or disabled the Console %#', async (response) => {
  const request = compose().mockResolvedValueOnce(signedIn()).mockResolvedValueOnce(response());
  await openConsole('/provider-settings', async () => {
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not verify/i);
    expect(request.mock.calls.map(([url]) => url)).toEqual(['/auth/session', '/api/capabilities']);
    expect(loadBackend).not.toHaveBeenCalled();
    expect(loadOptional).not.toHaveBeenCalled();
  });
});

it('keeps account management usable without loading worker, trace, ledger or sample code', async () => {
  const request = compose()
    .mockResolvedValueOnce(signedIn())
    .mockResolvedValueOnce(capabilities())
    .mockResolvedValueOnce(
      Response.json({
        state: 'active',
        deployment: { organization: 'example', environment: 'test', displayName: 'Test' },
        connectionId: 'x'.repeat(43),
        models: ['model'],
      }),
    )
    .mockResolvedValueOnce(
      Response.json({
        label: 'Personal',
        slot: 'default',
        state: 'active',
        project: 'local',
        connectionId: 'local-connection',
        revision: '1',
      }),
    );
  await openConsole('/provider-settings?demo=true', async () => {
    expect(await screen.findByRole('button', { name: 'Disconnect ChatGPT' })).toBeEnabled();
    expect(screen.queryByRole('link', { name: /dashboard/i })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Manage workers' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Check OpenRouter access' }));
    expect(await screen.findByRole('button', { name: 'Disconnect account' })).toBeEnabled();
    expect(screen.queryByRole('button', { name: 'Show events' })).toBeNull();
    await act(async () => {
      await vi.dynamicImportSettled();
    });
    expect(loadBackend).not.toHaveBeenCalled();
    expect(loadOptional).not.toHaveBeenCalled();
    expect(request.mock.calls.map(([url]) => url)).toEqual([
      '/auth/session',
      '/api/capabilities',
      '/auth/chatgpt/status',
      '/auth/provider/status',
    ]);
  });
});

it('hides setup and sample links when only the gateway and settings are enabled', async () => {
  compose()
    .mockResolvedValueOnce(signedIn())
    .mockResolvedValueOnce(capabilities('gateway'))
    .mockResolvedValueOnce(Response.json({ port: 8319, status: 'reachable' }));
  await openConsole('/gateway', async () => {
    expect(await screen.findByText('Listener reachable')).toBeVisible();
    expect(screen.queryByRole('link', { name: /sample data|setup/i })).toBeNull();
  });
});

it('mounts the production NATS Administration client after hosted Console sign-in', async () => {
  configure(relay, signIn);
  natsClient.loadInventory.mockResolvedValue(populateNatsAdministrationInventory());
  const request = vi.fn(async (path: RequestInfo | URL) =>
    String(path) === '/auth/session'
      ? signedIn()
      : String(path) === '/api/capabilities'
        ? capabilities('nats-administration')
        : new Response(null, { status: 404 }),
  );
  vi.stubGlobal('fetch', request);

  await openConsole('/nats-administration?environmentId=production', async () => {
    expect(await screen.findByRole('heading', { name: 'NATS Administration' })).toBeVisible();
    expect(await screen.findByText('production')).toBeVisible();
    expect(natsClient.loadInventory).toHaveBeenCalledWith('production', expect.anything());
    expect(createFakeBackend).not.toHaveBeenCalled();
  });
});

it('provides capabilities for NATS Administration in trusted proxy mode', async () => {
  configure(relay, proxy);
  natsClient.loadInventory.mockResolvedValue(populateNatsAdministrationInventory());
  const request = vi.fn(async (path: RequestInfo | URL) =>
    String(path) === '/api/capabilities' ? capabilities('nats-administration') : new Response(null, { status: 404 }),
  );
  vi.stubGlobal('fetch', request);

  await openConsole('/nats-administration?environmentId=production', async () => {
    expect(await screen.findByRole('heading', { name: 'NATS Administration' })).toBeVisible();
    expect(natsClient.loadInventory).toHaveBeenCalledWith('production', expect.anything());
    expect(request.mock.calls.map(([path]) => path)).toEqual(['/api/capabilities']);
  });
});

it('mounts the production NATS Administration client in the local Console branch', async () => {
  natsClient.loadInventory.mockResolvedValue(populateNatsAdministrationInventory());
  compose()
    .mockResolvedValueOnce(signedIn())
    .mockResolvedValueOnce(capabilities('nats-administration'));

  await openConsole('/nats-administration?environmentId=production', async () => {
    expect(await screen.findByRole('heading', { name: 'NATS Administration' })).toBeVisible();
    expect(natsClient.loadInventory).toHaveBeenCalledWith('production', expect.anything());
    expect(createFakeBackend).not.toHaveBeenCalled();
  });
});

it('keeps the trusted proxy directory closed when Console access is disabled', async () => {
  configure(relay, proxy);
  const { proxyAuthConfig, proxyIdentity } = await import('./features/provider-settings/test-support');
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(proxyAuthConfig))
    .mockResolvedValueOnce(Response.json(proxyIdentity()))
    .mockResolvedValueOnce(Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['board'] } }));
  vi.stubGlobal('fetch', request);
  await openConsole('/provider-settings?view=personal', async () => {
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not verify your session/i);
    expect(screen.queryByText('Console Viewer')).toBeNull();
    expect(request.mock.calls.map(([url]) => url)).toEqual([
      '/.well-known/trogonai-authentication',
      '/auth/session',
      '/api/capabilities',
    ]);
  });
});
describe('a deployed Console', () => {
  const boardOnly = () => Response.json({ kind: 'DashboardFeatures', spec: { enabled: ['board'] } });

  function serveBoard(discover = () => capabilities('board')) {
    configure(relay, signIn);
    const fetch = vi.fn(async (path: RequestInfo | URL) =>
      String(path) === '/auth/session'
        ? signedIn()
        : String(path) === '/api/capabilities'
          ? discover()
          : new Response(JSON.stringify({ state: 'not-configured', credentials: 'none' }), {
              headers: { 'Content-Type': 'application/json' },
            }),
    );
    vi.stubGlobal('fetch', fetch);
    vi.doMock('./lib/console-mode', () => ({ sampleData: false }));
    return fetch;
  }

  it('serves the Board instead of sample data', async () => {
    const fetch = serveBoard();
    await openConsole('/boards', async () => {
      expect(await screen.findByRole('alert')).toHaveTextContent('Board is not configured for this Console');
      expect(fetch).toHaveBeenCalledWith('/board/status', expect.anything());
      expect(createFakeBackend).not.toHaveBeenCalled();
    });
  });

  it('offers only the areas a real service backs', async () => {
    serveBoard();
    await openConsole('/boards', async () => {
      const nav = await screen.findByRole('navigation', { name: 'Primary' });
      expect(within(nav).getByRole('link', { name: 'Board' })).toHaveAttribute('href', '/boards');
      expect(within(nav).getByRole('link', { name: 'Provider settings' })).toHaveAttribute(
        'href',
        '/provider-settings',
      );
      expect(within(nav).getAllByRole('link')).toHaveLength(2);
      expect(screen.queryByText('In-memory fake')).not.toBeInTheDocument();
    });
  });

  it('serves the Board when it is the only enabled module', async () => {
    const fetch = serveBoard(boardOnly);
    await openConsole('/boards', async () => {
      expect(await screen.findByRole('alert')).toHaveTextContent('Board is not configured for this Console');
      expect(fetch).toHaveBeenCalledWith('/board/status', expect.anything());
    });
  });

  it('points from disabled Provider Settings to the Board without loading accounts', async () => {
    const fetch = serveBoard(boardOnly);
    await openConsole('/provider-settings', async () => {
      expect(await screen.findByRole('alert')).toHaveTextContent('This page is unavailable');
      expect(screen.getByRole('link', { name: 'Board' })).toHaveAttribute('href', '/boards');
      expect(screen.queryByRole('link', { name: 'Provider settings' })).toBeNull();
      expect(fetch.mock.calls.map(([path]) => String(path))).toEqual(['/auth/session', '/api/capabilities']);
    });
  });
});
