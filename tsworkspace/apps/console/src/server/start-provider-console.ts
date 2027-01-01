import { readFileSync } from 'node:fs';
import { isAbsolute, resolve } from 'node:path';

import { boardTerminalUpstream, boardUpstream } from './board-gateway.ts';
import { startBoardNats, type BoardNats } from './board-nats-config.ts';
import { createConsoleServer } from './console-http.ts';
import { DashboardConfigError, dashboardOptions } from './dashboard-features.ts';
import { refuseScheduler, SchedulerSetupError } from './hosted-scheduler.ts';
import { localhostTLS } from './localhost-tls.ts';
import { providerConsole } from './provider-console.ts';
import { RelayStartupError, checkProviderRelay, consoleListener } from './provider-relay.ts';

// TROGONAI_SANDBOX_API_KEY_FILE lets a local loopback Console open the Board terminal.
// The key stays in this process: it is never logged and never reaches the page.
function sandboxApiKey() {
  const path = process.env.TROGONAI_SANDBOX_API_KEY_FILE;
  if (path === undefined || path === '') return undefined;
  if (!isAbsolute(path)) throw new RelayStartupError('TROGONAI_SANDBOX_API_KEY_FILE must be an absolute path.');
  const key = readFileSync(path, 'utf8').trim();
  if (!/^[\x21-\x7e]{16,}$/.test(key)) {
    throw new RelayStartupError('TROGONAI_SANDBOX_API_KEY_FILE must hold one key of at least 16 printable characters.');
  }
  return key;
}

function requiredFile(name: string) {
  const path = process.env[name];
  if (!path || !isAbsolute(path)) throw new Error('Missing file');
  return readFileSync(path);
}

let boardNats: BoardNats | undefined;

async function start() {
  const { features, development } = dashboardOptions(process.argv.slice(2), { allowMkcert: true });
  refuseScheduler(process.env);
  const defaultOrigin = 'https://localhost:8443';
  const origin = development ? defaultOrigin : (process.env.VITE_PROVIDER_CONSOLE_ORIGIN ?? defaultOrigin);
  const { authMode, apiTokens, relayPort, natsAdministrationPort, port, host, proxyCAFile } = consoleListener(
    origin,
    process.env,
  );
  if (features.has('nats-administration') && natsAdministrationPort === undefined) {
    throw new RelayStartupError('Set TROGONAI_NATS_ADMINISTRATION_PORT when nats-administration is enabled.');
  }
  if (development) await checkProviderRelay(relayPort, origin);
  const board = boardUpstream(process.env.TROGONAI_BOARD_UPSTREAM_URL);
  boardNats = await startBoardNats(process.env, features.has('board'));
  const handler = providerConsole({
    features,
    dist: resolve(import.meta.dirname, '../../dist'),
    origin,
    relayPort,
    natsAdministrationPort,
    authMode,
    apiTokens,
    proxyCAFile,
    boardUpstream: board,
    boardNats,
    workflowUpstream: process.env.TROGONAI_WORKFLOWS_UPSTREAM_URL,
    boardTerminalUpstream: boardTerminalUpstream(process.env.TROGONAI_BOARD_TERMINAL_UPSTREAM_URL),
    sandboxApiKey: sandboxApiKey(),
  });
  const tls = development
    ? localhostTLS()
    : { cert: requiredFile('TROGONAI_PROVIDER_TLS_CERT_FILE'), key: requiredFile('TROGONAI_PROVIDER_TLS_KEY_FILE') };
  const { server } = createConsoleServer(tls, handler);
  server.on('upgrade', handler.upgrade);
  server.once('close', () => void boardNats?.close());
  server.on('error', () => {
    void boardNats?.close();
    console.error('Could not serve Provider Settings. Check the HTTPS port and certificate.');
    process.exitCode = 1;
  });
  server.listen(port, host, () => {
    if (!features.size) return console.log('Console disabled in dashboard configuration.');
    if (features.has('workflows') && process.env.TROGONAI_WORKFLOWS_UPSTREAM_URL)
      console.log('Open Workflows at %s/workflows', origin);
    if (features.has('provider-settings'))
      console.log('Open Provider Settings at %s/provider-settings?view=personal', origin);
    if (features.has('board') && board) console.log('Open Board at %s/boards', origin);
  });
}

try {
  await start();
} catch (error) {
  await boardNats?.close();
  console.error(
    error instanceof RelayStartupError || error instanceof DashboardConfigError || error instanceof SchedulerSetupError
      ? error.message
      : process.argv.includes('--mkcert')
        ? 'Cannot start managed Provider Settings. Check the Console build and the mkcert development CA.'
        : 'Cannot start Provider Settings. Check the Console build, HTTPS origin and absolute TROGONAI_PROVIDER_TLS_CERT_FILE and TROGONAI_PROVIDER_TLS_KEY_FILE paths.',
  );
  process.exitCode = 1;
}
