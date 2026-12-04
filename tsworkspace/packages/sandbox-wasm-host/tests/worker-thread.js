import { parentPort, Worker } from 'node:worker_threads';

export class ModuleWorker {
  static live = new Set();
  constructor() {
    this.thread = new Worker(new URL('./worker-thread.js', import.meta.url));
    ModuleWorker.live.add(this.thread);
    this.thread.once('exit', () => ModuleWorker.live.delete(this.thread));
    this.thread.on('message', (data) => this.onmessage?.({ data }));
    this.thread.on('error', (error) => this.onerror?.(error));
  }

  postMessage(message) {
    this.thread.postMessage(message);
  }

  terminate() {
    void this.thread.terminate();
  }
}

if (parentPort) {
  globalThis.self = {
    location: { origin: 'https://sandbox.test' },
    postMessage(message, transfer) {
      parentPort.postMessage(message, transfer);
    },
    close() {
      parentPort.close();
    },
  };
  await import('../src/worker.js');
  parentPort.on('message', (data) => self.onmessage({ data, origin: '' }));
}
