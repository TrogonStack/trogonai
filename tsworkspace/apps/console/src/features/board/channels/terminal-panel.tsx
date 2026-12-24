import type { board } from '@trogonai/proto';
import { useEffect, useMemo, useRef, useState, useSyncExternalStore, type FormEvent } from 'react';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

import { useBoardClient, useBoardSessionTag } from '../context';
import { boardRestPath, useBoardRest } from '../rest';
import { useBoardStatus } from '../status';
import { usePageHidden } from './page-lifecycle';
import { TerminalSession, terminalBinding } from './terminal';

export function TerminalPanel({
  boardId,
  thread,
  createSocket,
}: {
  boardId: string;
  thread: board.Thread | undefined;
  createSocket?: () => WebSocket;
}) {
  const client = useBoardClient();
  const rest = useBoardRest();
  const sessionTag = useBoardSessionTag();
  // Direct sign-in forwards Board calls but cannot open the terminal socket yet, so the server reports it apart.
  const terminal = useBoardStatus().data?.terminal === true;
  const session = useMemo(
    () =>
      new TerminalSession({
        readThread: (threadId, signal) => client.getThread({ boardId, threadId }, { signal }),
        probeRun: async (threadId, signal) =>
          (await rest(boardRestPath(boardId, 'threads', threadId, 'live-run'), { signal })).json(),
        sessionTag,
        createSocket,
      }),
    [boardId, client, rest, sessionTag, createSocket],
  );
  const state = useSyncExternalStore(session.subscribe, session.getSnapshot);
  // A page put in the back/forward cache releases its terminal, as the old Board page did.
  const hidden = usePageHidden();
  const binding = terminal && !hidden ? terminalBinding(boardId, thread) : undefined;
  const bindingKey = JSON.stringify(binding);
  useEffect(() => {
    session.update(bindingKey ? (JSON.parse(bindingKey) as ReturnType<typeof terminalBinding>) : undefined);
  }, [session, bindingKey]);
  useEffect(() => () => session.dispose(), [session]);
  const log = useRef<HTMLPreElement>(null);
  useEffect(() => {
    if (log.current) log.current.scrollTop = log.current.scrollHeight;
  }, [state.log]);
  const [line, setLine] = useState('');
  if (!binding) return null;
  const attached = state.phase === 'viewing' || state.phase === 'writing';
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!line || state.sending) return;
    const value = line;
    setLine('');
    void session.send(value);
  };
  return (
    <section aria-label="Sandbox terminal" className="flex flex-col gap-2">
      <div className="flex flex-wrap gap-2">
        {state.phase === 'idle' || state.phase === 'exited' ? (
          state.phase === 'idle' && state.worker === 'alive' ? (
            <>
              <Button size="sm" variant="outline" onClick={() => void session.attach(true)}>
                View terminal
              </Button>
              <Button size="sm" variant="outline" onClick={() => void session.attach(false)}>
                Resume with input
              </Button>
            </>
          ) : null
        ) : (
          <Button size="sm" variant="outline" onClick={() => session.detach()}>
            Detach
          </Button>
        )}
      </div>
      <p role="status" className="text-muted-foreground text-xs">
        {state.status}
      </p>
      {state.gap ? (
        <p role="alert" className="text-danger-ink text-xs">
          Output is incomplete. Earlier text is unavailable.
        </p>
      ) : null}
      {attached || state.log ? (
        <pre
          ref={log}
          tabIndex={0}
          aria-label="Terminal output"
          className="bg-muted max-h-72 overflow-auto rounded-md p-2 font-mono text-[12px] whitespace-pre-wrap"
        >
          {state.log}
        </pre>
      ) : null}
      {state.phase === 'writing' ? (
        <form onSubmit={submit} className="flex items-end gap-2">
          <div className="flex flex-1 flex-col gap-1">
            <Label htmlFor="terminal-line">Send a line to the running shell</Label>
            <Input
              id="terminal-line"
              value={line}
              maxLength={4096}
              autoComplete="off"
              spellCheck={false}
              onChange={(event) => setLine(event.target.value)}
            />
          </div>
          <Button type="submit" size="sm" disabled={state.sending}>
            Send line
          </Button>
        </form>
      ) : null}
    </section>
  );
}
