export class BrowserMachine {
  #worker;
  #assets;
  #options;
  #ready = Promise.withResolvers();
  #closed = Promise.withResolvers();
  #requests = new Map();
  #nextId = 1;
  #abort;

  static async open(assets, boot, options = {}) {
    options.signal?.throwIfAborted();
    const machine = new BrowserMachine(assets, options);
    try {
      machine.#worker.postMessage({
        kind: 'open',
        assets: machine.#assets,
        boot,
        devices: { network: options.network, metal: options.metal },
      });
      await machine.#ready.promise;
      return machine;
    } catch (error) {
      machine.close();
      throw error;
    }
  }

  constructor(assets, options) {
    this.#assets = { module: assets.module, disk: { ...assets.disk, chunks: new Map(assets.disk.chunks) } };
    this.#options = options;
    this.#worker = new Worker(new URL('./worker.js', import.meta.url), { type: 'module' });
    this.#worker.onerror = (event) => this.#finish({ kind: 'error', error: new Error(event.message) });
    this.#worker.onmessageerror = () =>
      this.#finish({ kind: 'error', error: new Error('Worker message could not be decoded') });
    this.#worker.onmessage = ({ data }) => this.#receive(data).catch((error) => this.#finish({ kind: 'error', error }));
    this.#abort = () => this.#finish({ kind: 'error', error: options.signal.reason });
    options.signal?.addEventListener('abort', this.#abort, { once: true });
  }

  get closed() {
    return this.#closed.promise;
  }

  async #receive(data) {
    switch (data.kind) {
      case 'ready':
        this.#ready.resolve();
        break;
      case 'console':
        await this.#options.onConsole?.(data.bytes);
        this.#worker?.postMessage({ kind: 'consumed' });
        break;
      case 'halted':
        this.#finish(data);
        break;
      case 'failed':
        this.#finish({ kind: 'error', error: new Error(data.message) });
        break;
      case 'snapshot':
      case 'snapshotError': {
        const request = this.#requests.get(data.id);
        this.#requests.delete(data.id);
        if (data.kind === 'snapshot') request?.resolve(data.state);
        else request?.reject(new Error(data.message));
        break;
      }
      default:
        throw new Error('Unexpected machine event');
    }
  }

  write(input) {
    if (!this.#worker) throw new Error('Machine is closed');
    const bytes = typeof input === 'string' ? new TextEncoder().encode(input) : input;
    this.#worker.postMessage({ kind: 'input', bytes });
  }

  async checkpoint() {
    if (!this.#worker) throw new Error('Machine is closed');
    const id = this.#nextId++;
    const request = Promise.withResolvers();
    this.#requests.set(id, request);
    this.#worker.postMessage({ kind: 'snapshot', id });
    return request.promise;
  }

  async fork(options = {}) {
    return BrowserMachine.open(
      this.#assets,
      { kind: 'checkpoint', state: await this.checkpoint() },
      {
        metal: this.#options.metal,
        ...options,
      },
    );
  }

  close() {
    this.#finish({ kind: 'closed' });
  }

  #finish(result) {
    if (!this.#worker) return;
    this.#options.signal?.removeEventListener('abort', this.#abort);
    this.#worker.terminate();
    this.#worker = undefined;
    const error = result.kind === 'error' ? result.error : new Error('Machine is closed');
    this.#ready.reject(error);
    for (const request of this.#requests.values()) request.reject(error);
    this.#requests.clear();
    this.#assets = undefined;
    this.#closed.resolve(result);
  }
}
