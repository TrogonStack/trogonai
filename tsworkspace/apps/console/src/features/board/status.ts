import { useQuery } from '@tanstack/react-query';
import { z } from 'zod';

import { boardKeys } from './query-keys';

const statusSchema = z.strictObject({
  state: z.enum(['ready', 'not-configured', 'credential-unavailable', 'sign-in-required', 'token-required']),
  credentials: z.enum(['proxy', 'server', 'session', 'token-entry', 'none']),
  // A server that does not report the terminal capability does not offer it.
  terminal: z.boolean().default(false),
  // Direct sign-in only: who Board sees, read from the token the Console server attaches.
  identity: z.strictObject({ issuer: z.string(), subject: z.string(), displayName: z.string().optional() }).optional(),
  // Direct sign-in only: names this sign-in on every Board call, so the server refuses the call once it is replaced.
  sessionTag: z
    .string()
    .regex(/^[A-Za-z0-9_-]+$/)
    .optional(),
});

export type BoardStatus = z.infer<typeof statusSchema>;

export async function loadBoardStatus(signal?: AbortSignal): Promise<BoardStatus> {
  const response = await fetch('/board/status', {
    credentials: 'same-origin',
    mode: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
    signal,
  });
  if (!response.ok) throw new Error(`Board status request failed with ${response.status}`);
  return statusSchema.parse(await response.json());
}

export function useBoardStatus() {
  return useQuery({ queryKey: boardKeys.status(), queryFn: ({ signal }) => loadBoardStatus(signal), retry: false });
}
