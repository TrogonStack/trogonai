import type { board } from '@trogonai/proto';

import { sandboxTerminalRef } from './model';

const maxLog = 65536;
const timeoutMs = 15_000;

export interface TerminalBinding {
  boardId: string;
  threadId: string;
  epoch: string;
  session: string;
  leaseId: string;
  terminalId: string;
}

// A terminal can be attached only while the task holds a live lease and reports a running shell.
export function terminalBinding(
  boardId: string,
  thread: board.Thread | undefined,
  now = Date.now(),
): TerminalBinding | undefined {
  const task = thread?.task;
  const lease = task?.lease;
  if (
    !thread?.threadId ||
    !task?.session ||
    !lease ||
    lease.epoch <= 0n ||
    task.liveRun?.liveness !== 'running' ||
    task.state !== 'claimed' ||
    !(Number(lease.expiresAtMs) > now)
  ) {
    return undefined;
  }
  const ref = sandboxTerminalRef(task.liveRun.terminal);
  if (!ref) return undefined;
  return {
    boardId,
    threadId: thread.threadId,
    epoch: lease.epoch.toString(),
    session: task.session,
    leaseId: ref.leaseId,
    terminalId: ref.terminalId,
  };
}

export const sameBinding = (a: TerminalBinding | undefined, b: TerminalBinding | undefined) =>
  JSON.stringify(a) === JSON.stringify(b);

// The Console server forwards the upgrade and holds the sandbox credential; the page opens a same-origin socket. A
// WebSocket carries no custom header, so the session this tab shows goes in the query, where the Console server checks it.
export function terminalSocketUrl(sessionTag?: string, location: Pick<Location, 'origin'> = window.location): string {
  const url = new URL('/v1/ws', location.origin);
  if (url.protocol === 'http:' && !['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)) {
    throw new Error('Terminal requires a secure connection.');
  }
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
  if (sessionTag) url.searchParams.set('session', sessionTag);
  return url.toString();
}

export type TerminalPhase = 'idle' | 'connecting' | 'viewing' | 'writing' | 'exited';

export interface TerminalState {
  phase: TerminalPhase;
  status: string;
  log: string;
  gap: boolean;
  sending: boolean;
}

interface Link {
  readOnly: boolean;
  socket?: WebSocket;
  attached: boolean;
  timer?: ReturnType<typeof setTimeout>;
  abort: AbortController;
}

export interface TerminalDeps {
  readThread: (threadId: string, signal: AbortSignal) => Promise<board.Thread>;
  sessionTag?: string;
  createSocket?: () => WebSocket;
}

const idle = (status: string, previous?: TerminalState): TerminalState => ({
  phase: 'idle',
  status,
  log: previous?.log ?? '',
  gap: previous?.gap ?? false,
  sending: false,
});

export class TerminalSession {
  private state: TerminalState = idle('');
  private listeners = new Set<() => void>();
  private binding: TerminalBinding | undefined;
  private link: Link | undefined;
  private lastSeq: number | undefined;
  private decoder = new TextDecoder();

  constructor(private readonly deps: TerminalDeps) {}

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  getSnapshot = () => this.state;

  private set(next: Partial<TerminalState>) {
    this.state = { ...this.state, ...next };
    for (const listener of this.listeners) listener();
  }

  update(next: TerminalBinding | undefined) {
    if (sameBinding(next, this.binding)) return;
    this.stop('Viewing does not take input control. Detach to change modes.');
    this.binding = next;
    this.lastSeq = undefined;
    this.decoder = new TextDecoder();
    this.state = { ...idle(next ? 'Viewing does not take input control. Detach to change modes.' : ''), log: '' };
    for (const listener of this.listeners) listener();
  }

  get bound() {
    return this.binding !== undefined;
  }

  private transmit(link: Link, action: string, payload: unknown) {
    link.socket?.send(JSON.stringify({ kind: 'request', id: action, tool: `sandbox_terminal_${action}`, payload }));
  }

  private stop(message: string, phase: TerminalPhase = 'idle') {
    const old = this.link;
    this.link = undefined;
    if (old) {
      clearTimeout(old.timer);
      old.abort.abort();
      try {
        if (old.attached && old.socket?.readyState === WebSocket.OPEN && this.binding) {
          this.transmit(old, 'detach', { terminal_id: this.binding.terminalId });
        }
        old.socket?.close();
      } catch {
        // The socket is gone either way.
      }
    }
    this.set({ phase, status: message, sending: false });
  }

  detach() {
    this.stop('Detached. The shell can keep running.');
  }

  dispose() {
    this.stop('');
    this.listeners.clear();
  }

  private output(event: Record<string, unknown>) {
    if (event.type === 'resync') {
      this.decoder = new TextDecoder();
      this.set({ log: '', gap: true });
      return;
    }
    const seq = event.seq;
    if (typeof seq !== 'number' || !Number.isSafeInteger(seq) || seq < 0) throw new Error('Bad sequence.');
    if (this.lastSeq !== undefined && seq <= this.lastSeq) return;
    if (seq !== (this.lastSeq ?? -1) + 1) {
      this.decoder = new TextDecoder();
      this.set({ gap: true });
    }
    if (event.type === 'exit') {
      const tail = this.decoder.decode();
      const code = Number.isInteger(event.exit_code) ? ` (${event.exit_code})` : '';
      this.set({ log: this.state.log + tail });
      this.stop(`Shell exited${code}.`, 'exited');
      return;
    }
    if (event.type !== 'data' || typeof event.data !== 'string') throw new Error('Bad event.');
    const bytes = Uint8Array.from(atob(event.data), (char) => char.charCodeAt(0));
    const text = this.state.log + this.decoder.decode(bytes, { stream: true });
    this.lastSeq = seq;
    this.set({ log: text.slice(-maxLog), gap: this.state.gap || text.length > maxLog });
  }

  private receive(link: Link, frame: Record<string, unknown>) {
    const binding = this.binding;
    if (!binding) return;
    if (frame.kind === 'event') {
      if (link.attached && frame.stream_id === binding.terminalId) {
        this.output(frame.event as Record<string, unknown>);
      }
      return;
    }
    if (frame.kind !== 'response') throw new Error('Bad frame.');
    clearTimeout(link.timer);
    if (!link.attached) {
      const result = frame.result as Record<string, unknown> | undefined;
      if (
        frame.id !== 'attach' ||
        result?.outcome !== 'opened' ||
        result.terminal_id !== binding.terminalId ||
        result.persistent !== true ||
        ((result.read_only as boolean | undefined) ?? false) !== link.readOnly
      ) {
        this.stop('Cannot attach. Check access, terminal availability and input ownership.');
        return;
      }
      link.attached = true;
      this.set({
        phase: link.readOnly ? 'viewing' : 'writing',
        status: link.readOnly ? 'Viewing only.' : 'You have input control.',
      });
    } else if (frame.id !== 'input' || (frame.result as Record<string, unknown> | undefined)?.outcome !== 'done') {
      this.stop('Input not confirmed. Check the shell before retrying.');
      return;
    }
    this.set({ sending: false });
  }

  // The thread is read again before attaching and before every line, so a lease that moved on is never driven.
  private async verify(link: Link): Promise<boolean> {
    const binding = this.binding;
    if (!binding) return false;
    const latest = await this.deps.readThread(binding.threadId, link.abort.signal);
    if (this.link !== link) return false;
    if (!sameBinding(terminalBinding(binding.boardId, latest), binding)) {
      this.update(undefined);
      return false;
    }
    return true;
  }

  async attach(readOnly: boolean) {
    if (!this.binding || this.link) return;
    const link: Link = { readOnly, attached: false, abort: new AbortController() };
    this.link = link;
    this.set({ phase: 'connecting', status: 'Connecting to the sandbox…' });
    link.timer = setTimeout(() => this.stop('Connection timed out.'), timeoutMs);
    try {
      if (!(await this.verify(link))) return;
      const socket = this.deps.createSocket
        ? this.deps.createSocket()
        : new WebSocket(terminalSocketUrl(this.deps.sessionTag));
      link.socket = socket;
      socket.onopen = () => {
        const binding = this.binding;
        if (this.link !== link || !binding) return;
        this.transmit(link, 'attach', {
          lease_id: binding.leaseId,
          terminal_id: binding.terminalId,
          resume_from: this.lastSeq,
          read_only: readOnly,
        });
      };
      socket.onmessage = (message) => {
        if (this.link !== link) return;
        try {
          this.receive(link, JSON.parse(String(message.data)) as Record<string, unknown>);
        } catch {
          this.stop('Invalid terminal response.');
        }
      };
      socket.onclose = () => {
        if (this.link === link) {
          this.stop(
            link.attached ? 'Disconnected. Reconnect to resume output.' : 'Sandbox sign-in or gateway unavailable.',
          );
        }
      };
    } catch {
      if (this.link === link) this.stop('Sandbox sign-in or gateway unavailable.');
    }
  }

  async send(line: string) {
    const link = this.link;
    const binding = this.binding;
    if (!link?.attached || link.readOnly || this.state.sending || !binding) return;
    this.set({ sending: true });
    link.timer = setTimeout(() => this.stop('Input not confirmed. Check the shell before retrying.'), timeoutMs);
    try {
      if (!(await this.verify(link))) return;
      if (link.socket?.readyState !== WebSocket.OPEN) throw new Error('Socket closed.');
      const bytes = new TextEncoder().encode(`${line}\n`);
      let binary = '';
      for (const byte of bytes) binary += String.fromCharCode(byte);
      this.transmit(link, 'input', { terminal_id: binding.terminalId, data: btoa(binary) });
    } catch {
      if (this.link === link) this.stop('Unable to verify the active task or send input.');
    }
  }
}
