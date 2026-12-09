import { type BoardOptions, board } from '@vercel/board';

import { type TrogonAiBackendOptions, trogonAiBackend } from './trogonai.ts';

export type TrogonBoardOptions = Omit<BoardOptions, 'backend' | 'fetch'> & {
  gateway: TrogonAiBackendOptions;
};

export function trogonBoard({ gateway, ...options }: TrogonBoardOptions) {
  const backend = trogonAiBackend(gateway);
  const team = board({ ...options, backend });
  return { team, backend, GET: team.fetch, POST: team.fetch };
}

export { type TrogonAiBackend, type TrogonAiBackendOptions, trogonAiBackend } from './trogonai.ts';
export { type NextNatsBlobClient, trogonAiBlob } from './trogonai-blob.ts';
