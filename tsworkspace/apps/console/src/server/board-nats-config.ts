import { isAbsolute } from 'node:path';

import { boardMethods } from './board-gateway.ts';
import { RelayStartupError } from './provider-relay.ts';

export type BoardNatsConfig = {
  server: string;
  credsFile: string;
  caFile?: string;
  inboxPrefix: string;
  tail: boolean;
};

export type BoardNats = Awaited<ReturnType<typeof import('./board-nats.ts').openBoardNats>>;

export function boardNatsConfig(env: NodeJS.ProcessEnv): BoardNatsConfig | undefined {
  const server = env.TROGONAI_BOARD_NATS_URL;
  const credsFile = env.TROGONAI_BOARD_NATS_CREDS_FILE;
  const caFile = env.TROGONAI_BOARD_NATS_CA_FILE;
  const inboxPrefix = env.TROGONAI_BOARD_NATS_INBOX_PREFIX;
  const tail = env.TROGONAI_BOARD_NATS_TAIL;
  if (!server && !credsFile && !caFile && !inboxPrefix && tail === undefined) return undefined;
  const url = server && URL.parse(server);
  if (
    !url ||
    url.protocol !== 'tls:' ||
    !url.hostname ||
    !url.port ||
    url.port === '0' ||
    url.username ||
    url.password ||
    url.pathname ||
    url.search ||
    url.hash ||
    server !== url.href
  ) {
    throw new RelayStartupError('Set TROGONAI_BOARD_NATS_URL to tls://host:port without credentials or a path.');
  }
  if (!credsFile || !isAbsolute(credsFile) || (caFile !== undefined && !isAbsolute(caFile))) {
    throw new RelayStartupError(
      'Board NATS requires an absolute credentials file path and an absolute CA path if set.',
    );
  }
  if (!inboxPrefix || !/^_INBOX(?:\.[a-zA-Z0-9_-]+)+$/.test(inboxPrefix)) {
    throw new RelayStartupError('Set TROGONAI_BOARD_NATS_INBOX_PREFIX to a private prefix under _INBOX.');
  }
  if (tail !== undefined && tail !== 'true' && tail !== 'false') {
    throw new RelayStartupError('Set TROGONAI_BOARD_NATS_TAIL to true or false.');
  }
  return { server, credsFile, caFile, inboxPrefix, tail: tail === 'true' };
}

export async function startBoardNats(env: NodeJS.ProcessEnv, boardEnabled: boolean): Promise<BoardNats | undefined> {
  const config = boardNatsConfig(env);
  if (!config) return undefined;
  if (!boardEnabled || !env.TROGONAI_BOARD_UPSTREAM_URL) {
    throw new RelayStartupError('Board NATS requires the Board dashboard and its HTTP upstream for REST calls.');
  }
  try {
    const bundle = new URL('../../server/dist/board-nats.js', import.meta.url);
    const bridge: typeof import('./board-nats.ts') = await import(bundle.href);
    return await bridge.openBoardNats(config, boardMethods);
  } catch {
    throw new RelayStartupError('Cannot start Board NATS. Check the server build, TLS, credentials and broker access.');
  }
}
