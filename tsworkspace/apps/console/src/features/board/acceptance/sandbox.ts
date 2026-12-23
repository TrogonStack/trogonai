import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { request } from 'node:https';

import type { Browser } from './gateways';
import type { Stack } from './stack';

// Node's WebSocket takes the request headers a browser would add by itself. The DOM type does not know about them.
type HeaderSocket = new (url: string, options: { headers: Record<string, string> }) => WebSocket;

export function openSocket(url: string, headers: Record<string, string>): WebSocket {
  return new (WebSocket as unknown as HeaderSocket)(url, { headers });
}

// How the Console answers a terminal upgrade: 101, or the status it refuses with.
export async function upgradeStatus(url: string, origin: string, cookie: string): Promise<number> {
  const call = request(url.replace(/^wss:/, 'https:'), {
    agent: false,
    headers: {
      Origin: origin,
      Cookie: cookie,
      Connection: 'Upgrade',
      Upgrade: 'websocket',
      'Sec-WebSocket-Key': Buffer.from(randomUUID().slice(0, 16)).toString('base64'),
      'Sec-WebSocket-Version': '13',
    },
  });
  call.end();
  const answered = once(call, 'response').then(([response]) => {
    response.resume();
    return response.statusCode as number;
  });
  const upgraded = once(call, 'upgrade').then(([, socket]) => {
    socket.destroy();
    return 101;
  });
  return Promise.any([answered, upgraded]);
}

export function consoleSocket(browser: Browser, url: string): WebSocket {
  return openSocket(url, { Origin: browser.origin, Cookie: browser.cookie });
}

type Reply = { id?: string; kind: string; result?: Record<string, unknown>; error?: unknown };

// The agent's side of the sandbox: it speaks to the sandbox gateway directly, with its own credential.
export class AgentSandbox {
  private readonly waiting = new Map<string, (reply: Reply) => void>();

  private constructor(private readonly socket: WebSocket) {
    socket.onmessage = (message) => {
      const reply = JSON.parse(String(message.data)) as Reply;
      if (reply.kind !== 'event') this.waiting.get(reply.id ?? '')?.(reply);
    };
  }

  static async connect({ sandbox }: Stack): Promise<AgentSandbox> {
    const session = await fetch(`${sandbox.gateway}/v1/sessions`, {
      method: 'POST',
      headers: { 'X-Sandbox-API-Key': readFileSync(sandbox.keyFile, 'utf8').trim() },
    });
    if (!session.ok) throw new Error(`the sandbox gateway answered ${session.status}`);
    const { token } = (await session.json()) as { token: string };
    const socket = openSocket(`${sandbox.gateway.replace(/^http/, 'ws')}/v1/ws`, { Authorization: `Bearer ${token}` });
    const agent = new AgentSandbox(socket);
    await new Promise((opened, refused) => {
      socket.onopen = opened;
      socket.onerror = refused;
    });
    return agent;
  }

  async call(tool: string, payload: unknown): Promise<Record<string, unknown>> {
    const id = randomUUID();
    const reply = await new Promise<Reply>((resolve) => {
      this.waiting.set(id, resolve);
      this.socket.send(JSON.stringify({ kind: 'request', id, tool, payload }));
    });
    this.waiting.delete(id);
    if (!reply.result) throw new Error(`${tool} failed: ${JSON.stringify(reply)}`);
    return reply.result;
  }

  // Leases a sandbox and leaves a persistent shell running in it, with nobody attached.
  async startShell(agent: string): Promise<{ leaseId: string; terminalId: string }> {
    const lease = await this.call('sandbox_lease', {
      tenant: 'dev',
      provider_pref: ['subprocess'],
      ttl_seconds: 300,
      idempotency_key: randomUUID(),
      spec: {
        image: { kind: 'registry', reference: { registry: '', repository: agent } },
        workspace: { empty: {} },
        cpu_seconds: 10,
        memory_mib: 512,
        env: {},
        privileged: false,
        boot_mode: 'entrypoint_default',
      },
    });
    if (typeof lease.lease_id !== 'string') throw new Error(`no lease: ${JSON.stringify(lease)}`);
    const terminal = await this.call('sandbox_terminal_open', {
      lease_id: lease.lease_id,
      cols: 80,
      rows: 24,
      persistent: true,
    });
    if (typeof terminal.terminal_id !== 'string') throw new Error(`no terminal: ${JSON.stringify(terminal)}`);
    await this.call('sandbox_terminal_detach', { terminal_id: terminal.terminal_id });
    return { leaseId: lease.lease_id, terminalId: terminal.terminal_id };
  }

  close() {
    this.socket.close();
  }
}
