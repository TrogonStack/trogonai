import type { board } from '@trogonai/proto';
import { z } from 'zod';

import { sandboxTerminalRef } from './model';

const maxLog = 65536;
const timeoutMs = 15_000;
const recheckMs = 15_000;
const hint = 'Viewing does not take input control. Detach to change modes.';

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

const verifiedRun = z.object({
  verified: z.literal(true),
  epoch: z.string(),
  session: z.string(),
  terminal: z.string(),
  instance: z.string().min(1),
});

// The live run a thread records only shows what a worker last wrote, and a worker that crashed leaves it behind. Names
// the worker process that answered Board's probe just now, or nothing unless it holds exactly the bound run.
function confirmingInstance(answer: unknown, binding: TerminalBinding): string | undefined {
  const { data: run } = verifiedRun.safeParse(answer);
  const holds =
    run?.epoch === binding.epoch &&
    run.session === binding.session &&
    run.terminal === `sandbox-terminal:${binding.leaseId}:${binding.terminalId}`;
  return holds ? run.instance : undefined;
}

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
  // Whether Board last found the worker process alive. The terminal is offered only while it is.
  worker: 'checking' | 'alive' | 'unavailable';
  status: string;
  log: string;
  gap: boolean;
  sending: boolean;
}

interface Link {
  readOnly: boolean;
  socket?: WebSocket;
  attached: boolean;
  // The worker process that confirmed the run this link attached to.
  instance?: string;
  timer?: ReturnType<typeof setTimeout>;
  abort: AbortController;
}

export interface TerminalDeps {
  readThread: (threadId: string, signal: AbortSignal) => Promise<board.Thread>;
  // Asks Board to probe the worker that runs the thread's task now.
  probeRun: (threadId: string, signal: AbortSignal) => Promise<unknown>;
  sessionTag?: string;
  createSocket?: () => WebSocket;
}

const idle = (status: string): TerminalState => ({
  phase: 'idle',
  worker: 'checking',
  status,
  log: '',
  gap: false,
  sending: false,
});

export class TerminalSession {
  private state: TerminalState = idle('');
  private listeners = new Set<() => void>();
  private binding: TerminalBinding | undefined;
  private link: Link | undefined;
  private lastSeq: number | undefined;
  private decoder = new TextDecoder();
  private checking: AbortController | undefined;
  private recheck: ReturnType<typeof setTimeout> | undefined;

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
    this.stop('');
    clearTimeout(this.recheck);
    this.checking?.abort();
    this.checking = undefined;
    this.binding = next;
    this.clearScreen();
    this.set(idle(next ? "Checking whether the task's agent process answers…" : ''));
    if (next) void this.check(next);
  }

  private clearScreen() {
    this.lastSeq = undefined;
    this.decoder = new TextDecoder();
    this.set({ log: '', gap: false });
  }

  private async probe(binding: TerminalBinding, signal: AbortSignal): Promise<string | undefined> {
    try {
      return confirmingInstance(await this.deps.probeRun(binding.threadId, signal), binding);
    } catch {
      return undefined;
    }
  }

  private async check(binding: TerminalBinding) {
    const checking = (this.checking = new AbortController());
    const timer = setTimeout(() => checking.abort(), timeoutMs);
    const instance = await this.probe(binding, checking.signal);
    clearTimeout(timer);
    if (this.checking !== checking) return;
    this.settle(instance);
    this.recheck = setTimeout(() => void this.check(binding), recheckMs);
  }

  // Takes in what a probe found. False means the link, if there was one, is over: its worker process is gone, or
  // another one took its place, and an attachment belongs to the process that confirmed it.
  private settle(instance: string | undefined): boolean {
    if (!instance) {
      if (this.state.phase !== 'exited') {
        this.stop("The task's agent process does not answer. The terminal is unavailable.");
      }
      this.clearScreen();
      this.set({ worker: 'unavailable' });
      return false;
    }
    if (this.link?.instance && this.link.instance !== instance) {
      this.stop("The task's agent process changed. Attach again to continue.");
      this.clearScreen();
      return false;
    }
    if (this.state.worker !== 'alive') {
      this.set({ worker: 'alive', status: this.state.phase === 'idle' ? hint : this.state.status });
    }
    return true;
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
    this.update(undefined);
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

  // The thread is read and its worker probed again before attaching and before every line, so a lease that moved on or
  // lost its worker is never driven.
  private async verify(link: Link): Promise<boolean> {
    const binding = this.binding;
    if (!binding) return false;
    const latest = await this.deps.readThread(binding.threadId, link.abort.signal);
    if (this.link !== link) return false;
    if (!sameBinding(terminalBinding(binding.boardId, latest), binding)) {
      this.update(undefined);
      return false;
    }
    const instance = await this.probe(binding, link.abort.signal);
    if (this.link !== link || !this.settle(instance)) return false;
    link.instance = instance;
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
