import { resolveAsset } from './asset.js';
import { fillBootSeed } from './boot-entropy.js';
import { checkpointBlob, readCheckpoint } from './checkpoint.js';
import { sha256 } from './digest.js';
import { prepareDisk } from './disk.js';
import { MetalCompute } from './metal.js';
import { GuestNetwork } from './network.js';

const text = new TextDecoder();
const inputLimit = 65536;
const statsBytes = 8 * 8;
const required = [
  'wasm_alloc',
  'wasm_dealloc',
  'vm_configure_disk',
  'vm_cold_boot',
  'vm_restore_snapshot',
  'vm_step_batch',
  'vm_stats',
  'vm_drain_console',
  'vm_console_ptr',
  'vm_push_console_input',
  'vm_last_error_ptr',
  'vm_last_error_len',
  'vm_save_snapshot',
  'vm_snapshot_ptr',
  'vm_snapshot_len',
  'vm_snapshot_clear',
  'vm_destroy',
];

export class CoreMachine {
  #api;
  #runtimeDigest;
  #diskDigest;
  #stats;
  #network;
  #metal;

  static async open(assets, boot, devices = {}) {
    const [moduleBytes, disk] = await Promise.all([
      resolveAsset(assets.module).then((blob) => blob.arrayBuffer()),
      prepareDisk(assets.disk),
    ]);
    const [module, digest] = await Promise.all([WebAssembly.compile(moduleBytes), sha256(moduleBytes)]);
    let api;
    const imports = {
      env: {
        host_fetch_disk_chunk(index, address, capacity) {
          const chunk = disk.packed.get(index >>> 0);
          if (!chunk || chunk.byteLength > capacity >>> 0) return -1;
          new Uint8Array(api.memory.buffer, address >>> 0, chunk.byteLength).set(chunk);
          return chunk.byteLength;
        },
      },
    };
    api = (await WebAssembly.instantiate(module, imports)).exports;
    if (!(api.memory instanceof WebAssembly.Memory) || !required.every((name) => typeof api[name] === 'function')) {
      throw new TypeError('Incompatible core machine module');
    }
    const machine = new CoreMachine(api, digest, disk.digest);
    try {
      machine.#withInput(disk.bitmap, (p, n) =>
        machine.#check(api.vm_configure_disk(BigInt(disk.size), disk.chunkBytes, disk.compressionId, p, n)),
      );
      if (devices.metal)
        machine.#metal = await MetalCompute.open(api, (b, fn) => machine.#withInput(b, fn), devices.metal);
      await machine.#boot(boot);
      if (devices.network) {
        machine.#network = await GuestNetwork.open(
          api,
          (packet) => machine.#withInput(packet, (p, n) => api.vm_net_push_wisp(p, n)),
          devices.network,
        );
      }
      return machine;
    } catch (error) {
      machine.close();
      throw error;
    }
  }

  constructor(api, runtimeDigest, diskDigest) {
    this.#api = api;
    this.#runtimeDigest = runtimeDigest;
    this.#diskDigest = diskDigest;
    this.#stats = this.#allocate(statsBytes);
  }

  #allocate(size) {
    const address = this.#api.wasm_alloc(size) >>> 0;
    if (!address) throw new RangeError('Machine input allocation failed');
    return address;
  }

  #withInput(bytes, consume) {
    const address = this.#allocate(bytes.length);
    try {
      new Uint8Array(this.#api.memory.buffer, address, bytes.length).set(bytes);
      return consume(address, bytes.length);
    } finally {
      this.#api.wasm_dealloc(address, bytes.length);
    }
  }

  #view(pointer, length) {
    return new Uint8Array(this.#api.memory.buffer, pointer >>> 0, length >>> 0);
  }

  #check(code) {
    if (code !== 0) {
      const message = this.#view(this.#api.vm_last_error_ptr(), this.#api.vm_last_error_len());
      throw new Error(text.decode(message) || 'Machine operation failed');
    }
  }

  async #boot(boot) {
    if (boot.kind === 'checkpoint' || boot.kind === 'bootSnapshot') {
      const state =
        boot.kind === 'checkpoint'
          ? await readCheckpoint(boot.state, this.#runtimeDigest, this.#diskDigest)
          : new Uint8Array(await (await resolveAsset(boot.state)).arrayBuffer());
      const tag = text.decode(state.subarray(0, 8));
      if (tag === 'TRGARM25') throw new Error('Darwin checkpoint requires a fresh kernel resume boundary');
      if (tag === 'TRGARM26') {
        if (typeof this.#api.vm_restore_clone !== 'function') throw new Error('Core lacks Darwin RAM clone support');
        this.#withInput(state, (p, n) => {
          const seed = new Uint8Array(32);
          try {
            crypto.getRandomValues(seed);
            if (!seed.some(Boolean)) throw new Error('Unusable clone entropy');
            const epoch = BigInt(Date.now()) * 1000n;
            this.#withInput(seed, (sp, sn) => this.#check(this.#api.vm_restore_clone(p, n, epoch, sp, sn)));
          } finally {
            seed.fill(0);
          }
        });
      } else {
        this.#withInput(state, (p, n) => this.#check(this.#api.vm_restore_snapshot(p, n)));
      }
      return;
    }
    if (boot.kind !== 'cold') throw new TypeError('Unknown boot mode');
    if (!Number.isInteger(boot.memoryMiB) || boot.memoryMiB <= 0 || boot.memoryMiB > 4095) {
      throw new RangeError('Invalid guest RAM size');
    }
    const [kernel, initrd] = await Promise.all(
      [boot.kernel, boot.initrd].map(async (input) => (await resolveAsset(input)).arrayBuffer()),
    );
    if (!kernel.byteLength || !initrd.byteLength) throw new RangeError('Missing boot image');
    const inputs = [
      new Uint8Array(kernel),
      new Uint8Array(initrd),
      new TextEncoder().encode(boot.arguments),
      fillBootSeed(boot.entropy),
    ];
    const pointers = [];
    try {
      for (const input of inputs) {
        const pointer = this.#allocate(input.length);
        pointers.push([pointer, input.length]);
        this.#view(pointer, input.length).set(input);
      }
      this.#check(
        this.#api.vm_cold_boot(
          boot.memoryMiB,
          Date.now() / 1000,
          ...pointers[0],
          ...pointers[1],
          Number(boot.initrdGzip),
          ...pointers[2],
          ...pointers[3],
        ),
      );
    } finally {
      inputs[3].fill(0);
      for (const [p, n] of pointers) this.#api.wasm_dealloc(p, n);
    }
  }

  write(bytes) {
    for (let offset = 0; offset < bytes.length; offset += inputLimit) {
      this.#withInput(bytes.subarray(offset, offset + inputLimit), (p, n) => this.#api.vm_push_console_input(p, n));
    }
  }

  async step() {
    this.#api.vm_net_poll?.(performance.now());
    this.#api.vm_step_batch(500000);
    await this.#metal?.tick();
    await this.#network?.tick();
    const size = this.#api.vm_drain_console();
    const output = size ? this.#view(this.#api.vm_console_ptr(), size).slice() : undefined;
    this.#api.vm_stats(this.#stats);
    const stats = new DataView(this.#api.memory.buffer, this.#stats, statsBytes);
    const reason = Number(stats.getBigUint64(16, true));
    if (stats.getBigUint64(24, true) === 0n) return { output, reason, halted: false };
    const exit = {
      kind: 'halted',
      reason,
      programCounter: stats.getBigUint64(0, true),
      instructions: stats.getBigUint64(8, true),
    };
    const op = this.#api.vm_fault_instruction?.();
    if (typeof op === 'bigint' && op >= 0n && op <= 0xffffffffn) exit.instruction = Number(op);
    return { output, reason, halted: true, exit };
  }

  async snapshot() {
    if (this.#network?.busy) throw new Error('Close guest network streams before saving a checkpoint');
    if (this.#metal?.busy) throw new Error('Release guest GPU resources before saving a checkpoint');
    this.#check(this.#api.vm_save_snapshot(1));
    let state;
    try {
      state = this.#view(this.#api.vm_snapshot_ptr(), this.#api.vm_snapshot_len()).slice();
    } finally {
      this.#api.vm_snapshot_clear();
    }
    return checkpointBlob(this.#runtimeDigest, this.#diskDigest, state);
  }

  close() {
    if (!this.#stats) return;
    this.#network?.close();
    this.#metal?.close();
    this.#api.wasm_dealloc(this.#stats, statsBytes);
    this.#stats = 0;
    this.#api.vm_destroy();
  }
}
