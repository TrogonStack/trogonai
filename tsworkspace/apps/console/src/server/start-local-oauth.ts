import { homedir } from 'node:os';
import { join, resolve } from 'node:path';

import { OTLPTraceExporter } from '@opentelemetry/exporter-trace-otlp-http';

import { boardTerminalUpstream, boardUpstream, localBoardGateway } from './board-gateway.ts';
import { startBoardNats, type BoardNats } from './board-nats-config.ts';
import { composeGateway, composeTLS } from './compose-demo.ts';
import { createConsoleServer } from './console-http.ts';
import { DashboardConfigError, dashboardOptions } from './dashboard-features.ts';
import { hostedScheduler, refuseScheduler, SchedulerSetupError } from './hosted-scheduler.ts';
import { gatewayProbe } from './llm-gateway.ts';
import { localOAuth } from './local-oauth.ts';
import { localhostTLS } from './localhost-tls.ts';
import { managedLocal } from './managed-local.ts';
import { loadPlanDeployment } from './plan-config.ts';
import { providerConsole } from './provider-console.ts';

let boardNats: BoardNats | undefined;

async function start() {
  const { features } = dashboardOptions(process.argv.slice(2));
  const compose = process.env.TROGONAI_COMPOSE_DEMO === '1';
  if (!compose) refuseScheduler(process.env);
  const scheduler = compose ? await hostedScheduler(process.env, features) : undefined;
  const boardConfigured =
    compose &&
    (boardUpstream(process.env.TROGONAI_BOARD_UPSTREAM_URL) !== undefined ||
      boardTerminalUpstream(process.env.TROGONAI_BOARD_TERMINAL_UPSTREAM_URL) !== undefined);

  const port = Number(process.env.TROGONAI_LOCAL_CONSOLE_PORT ?? '8443');
  if (!Number.isInteger(port) || port < 1024 || port > 65535) {
    throw new Error('TROGONAI_LOCAL_CONSOLE_PORT must be a port from 1024 to 65535');
  }
  const origin = 'https://localhost:' + port;
  const exportTraces = process.env.OTEL_EXPORTER_OTLP_TRACES_ENDPOINT || process.env.OTEL_EXPORTER_OTLP_ENDPOINT;
  const directory = join(homedir(), '.local', 'share', 'trogonai', 'console');
  const deployment = loadPlanDeployment(process.env.TROGONAI_CONSOLE_CONFIG_FILE);
  const client = managedLocal(join(directory, 'backend-' + port + '.sock'), origin, compose);
  const ready = await client.request('/ready', '', undefined);
  if (!ready.ok) throw new Error('The local backend is not ready: HTTP ' + ready.status);
  const config = await ready.json();
  if (
    config.origin !== origin ||
    config.organization !== deployment.organization ||
    config.environment !== deployment.environment ||
    config.displayName !== deployment.displayName
  )
    throw new Error('The local backend serves a different port or deployment');
  const backend = localOAuth(
    origin,
    client,
    deployment,
    exportTraces ? new OTLPTraceExporter() : undefined,
    config.issuer,
  );
  boardNats = await startBoardNats(process.env, compose && features.has('provider-settings') && features.has('board'));
  const handler = providerConsole({
    features,
    dist: process.env.TROGONAI_CONSOLE_TEST_DIST ?? resolve(import.meta.dirname, '../../dist'),
    origin,
    localOAuth: backend,
    probe:
      compose && features.has('gateway')
        ? gatewayProbe(process.env.TROGONAI_LLM_GATEWAY_PORT, 'host.docker.internal')
        : undefined,
    gateway: compose ? composeGateway() : undefined,
    composeIssuer: compose ? config.issuer : undefined,
    board: compose ? localBoardGateway(process.env, origin, boardNats) : undefined,
    boardConfigured,
    scheduler,
  });
  const { server } = createConsoleServer(compose ? composeTLS(directory) : localhostTLS(), handler);
  server.on('upgrade', handler.upgrade);
  server.once('close', () => {
    backend.close();
    handler.close();
    void boardNats?.close();
  });
  server.on('error', () => {
    void boardNats?.close();
    backend.close();
    console.error('Cannot listen for local OAuth. Check the local Console port.');
    process.exitCode = 1;
  });
  server.listen(port, compose ? '0.0.0.0' : '127.0.0.1', () => {
    if (!features.has('provider-settings')) return console.log('Console disabled in dashboard configuration.');
    console.log('Local managed Console. Open %s/provider-settings?view=personal', origin);
    console.log(
      'ChatGPT application %s (%s / %s)',
      deployment.displayName,
      deployment.organization,
      deployment.environment,
    );
  });
}

try {
  await start();
} catch (error) {
  await boardNats?.close();
  // The Compose path parses the saved leaf key, so its errors can quote it.
  console.error(
    error instanceof DashboardConfigError || error instanceof SchedulerSetupError
      ? error.message
      : process.env.TROGONAI_COMPOSE_DEMO === '1'
        ? 'Cannot start the Compose Console. Verify setup and backend health.'
        : 'Cannot start the local Console. Run mise run provider-demo:up from the repository root. Check the deployment, port, build and mkcert. Cause: ' +
          (error instanceof Error ? error.message : String(error)),
  );
  process.exitCode = 1;
}
