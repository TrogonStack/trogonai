const utf8 = new TextEncoder();
const text = new TextDecoder('utf-8', { fatal: true });

class UnsupportedCompute extends Error {}

class Request {
  constructor(bytes) {
    this.bytes = bytes;
    this.data = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }
  u16(offset) {
    return this.data.getUint16(offset, true);
  }
  u32(offset) {
    return this.data.getUint32(offset, true);
  }
  u64(offset) {
    return this.data.getBigUint64(offset, true);
  }
  size(offset) {
    const value = Number(this.u64(offset));
    if (!Number.isSafeInteger(value)) throw new RangeError('GPU size exceeds host limits');
    return value;
  }
  slice(offset, length) {
    if (!Number.isSafeInteger(offset + length) || offset < 0 || length < 0 || offset + length > this.bytes.length)
      throw new RangeError('Truncated GPU record');
    return this.bytes.subarray(offset, offset + length);
  }
}

function lookup(map, key) {
  if (!map.has(key)) throw new RangeError('Unknown GPU resource');
  return map.get(key);
}

function aligned(size) {
  return Math.ceil(size / 4) * 4;
}

export class MetalCompute {
  #api;
  #input;
  #device;
  #buffers = new Map();
  #libraries = new Map();
  #functions = new Map();
  #pipelines = new Map();
  #active = false;
  #generation;
  #lost = false;

  static async open(api, input, options) {
    const shm = options.sharedMemoryMiB ?? 64;
    if (!Number.isInteger(shm) || shm < 16 || shm > 256) throw new RangeError('Invalid GPU shared memory size');
    const adapter = await navigator.gpu?.requestAdapter();
    if (!adapter) throw new Error('A WebGPU compute adapter is required');
    const device = await adapter.requestDevice();
    try {
      const limits = device.limits;
      const status = input(utf8.encode('WebGPU compute'), (p, n) =>
        api.vm_configure_metal(
          1,
          p,
          n,
          shm,
          BigInt(Math.min(limits.maxStorageBufferBindingSize, limits.maxBufferSize, shm * 1048576)),
          limits.maxComputeWorkgroupSizeX,
          limits.maxComputeWorkgroupSizeY,
          limits.maxComputeWorkgroupSizeZ,
          limits.maxComputeWorkgroupStorageSize,
          limits.minStorageBufferOffsetAlignment,
          limits.maxComputeWorkgroupsPerDimension,
          Number(
            ['vm_metal_list_metallib_kernels', 'vm_metal_compile_metallib', 'vm_metal_compile_out_ptr'].every(
              (name) => typeof api[name] === 'function',
            ),
          ),
        ),
      );
      if (status !== 0) throw new Error('Core refused WebGPU configuration');
      return new MetalCompute(api, input, device);
    } catch (error) {
      device.destroy();
      throw error;
    }
  }

  constructor(api, input, device) {
    this.#api = api;
    this.#input = input;
    this.#device = device;
    device.lost.then(() => {
      this.#lost = true;
    });
  }

  #shared() {
    return new Uint8Array(
      this.#api.memory.buffer,
      this.#api.vm_metal_shm_ptr() >>> 0,
      this.#api.vm_metal_shm_len() >>> 0,
    );
  }

  #compiledResult(length) {
    if (length === -95) throw new UnsupportedCompute('Unsupported Metal compute shader');
    if (length === -22) throw new RangeError('Malformed Metal library');
    if (length === -7) throw new RangeError('Metal shader exceeds translation limits');
    if (length <= 0 || length > 32 * 1048576) throw new Error('Metal library translation failed');
    return new Uint8Array(this.#api.memory.buffer, this.#api.vm_metal_compile_out_ptr() >>> 0, length).slice();
  }

  async tick() {
    if (this.#lost) throw new Error('WebGPU device lost');
    const generation = this.#api.vm_metal_reset_gen();
    if (this.#generation !== generation) {
      this.#clear();
      this.#generation = generation;
    }
    for (let iteration = 0; iteration < 32 && this.#api.vm_metal_has_pending_req(); iteration++) {
      const length = this.#api.vm_metal_take_req() >>> 0;
      if (!length) break;
      if (length < 24 || length > 34 * 1048576) throw new RangeError('Invalid Metal request');
      const request = new Request(
        new Uint8Array(this.#api.memory.buffer, this.#api.vm_metal_req_ptr() >>> 0, length).slice(),
      );
      const id = request.u64(0);
      let extra = new Uint8Array(),
        arg = 0n,
        status = 0;
      this.#active = true;
      try {
        const result = await this.#handle(request);
        if (result instanceof Uint8Array) extra = result;
        else if (typeof result === 'bigint') arg = result;
      } catch (error) {
        status = error instanceof UnsupportedCompute ? -95 : error instanceof RangeError ? -22 : -101;
        extra = utf8.encode(error.message).slice(0, 256);
      } finally {
        this.#active = false;
      }
      if (id !== 0n) {
        const result = extra.length
          ? this.#input(extra, (p, n) => this.#api.vm_metal_complete_req(id, status, arg, 0n, p, n))
          : this.#api.vm_metal_complete_req(id, status, arg, 0n, 0, 0);
        if (result !== 0) throw new Error('Core rejected GPU completion');
      }
    }
  }

  async #handle(r) {
    const h = r.u64(16);
    switch (r.u32(8)) {
      case 1: {
        const start = r.size(24),
          allocated = r.size(32),
          size = r.size(40);
        if (!size || size > allocated || start + allocated > this.#shared().length)
          throw new RangeError('Invalid GPU buffer range');
        this.#buffers.set(h, { start, size });
        break;
      }
      case 2:
        this.#buffers.delete(h);
        break;
      case 3: {
        const bytes = r.slice(28, r.u32(24));
        const names = this.#input(bytes, (p, n) =>
          this.#compiledResult(this.#api.vm_metal_list_metallib_kernels(p, n)),
        );
        this.#libraries.set(h, { bytes, names: new Set(text.decode(names).split('\0').filter(Boolean)) });
        if (this.#api.vm_metal_response_capacity) {
          const fit = names.subarray(0, this.#api.vm_metal_response_capacity());
          return fit.subarray(0, fit.lastIndexOf(0) + 1);
        }
        return names;
      }
      case 4:
        this.#libraries.delete(h);
        break;
      case 5: {
        const library = lookup(this.#libraries, r.u64(24)),
          nameBytes = r.slice(40, r.u32(32)),
          name = text.decode(nameBytes);
        if (!library.names.has(name)) throw new RangeError('Metal function missing');
        const count = r.u32(36),
          data = r.bytes.subarray(40 + nameBytes.length);
        const constants = new Uint8Array(4 + data.length);
        new DataView(constants.buffer).setUint32(0, count, true);
        constants.set(data, 4);
        this.#functions.set(h, { library, nameBytes, constants });
        break;
      }
      case 6:
        this.#functions.delete(h);
        break;
      case 7: {
        this.#pipelines.set(h, { fn: lookup(this.#functions, r.u64(24)), variants: new Map() });
        return BigInt(this.#device.limits.maxComputeInvocationsPerWorkgroup) | (1n << 32n);
      }
      case 8:
        this.#pipelines.delete(h);
        break;
      case 9:
        await this.#commit(r.slice(36, r.u32(32)));
        break;
      case 10:
        await this.#device.queue.onSubmittedWorkDone();
        break;
      case 11: {
        let pos = 24;
        for (const map of [this.#pipelines, this.#functions, this.#libraries, this.#buffers]) {
          const count = r.u32(pos);
          pos += 4;
          for (let i = 0; i < count; i++, pos += 8) map.delete(r.u64(pos));
        }
        break;
      }
      default:
        throw new UnsupportedCompute('Unsupported Metal host operation');
    }
  }

  async #variant(pipeline, group, dynamicBytes) {
    const key = [...group, dynamicBytes].join(',');
    if (pipeline.variants.has(key)) return pipeline.variants.get(key);
    if (pipeline.variants.size >= 64) throw new RangeError('GPU pipeline variant limit');
    const { library, nameBytes, constants } = pipeline.fn;
    const encoded = this.#input(library.bytes, (lp, ln) =>
      this.#input(nameBytes, (np, nn) =>
        this.#input(constants, (cp, cn) =>
          this.#compiledResult(this.#api.vm_metal_compile_metallib(lp, ln, np, nn, ...group, cp, cn, dynamicBytes)),
        ),
      ),
    );
    const spec = JSON.parse(text.decode(encoded));
    if (
      !Array.isArray(spec.bindings) ||
      spec.bindings.some((b) => b.group !== 0 || !Number.isInteger(b.binding) || b.binding < 0 || b.binding >= 31)
    )
      throw new UnsupportedCompute('Unsupported Metal resource binding');
    const module = this.#device.createShaderModule({ code: spec.wgsl });
    const gpu = await this.#device.createComputePipelineAsync({
      layout: 'auto',
      compute: { module, entryPoint: spec.entryPoint },
    });
    const variant = { gpu, bindings: spec.bindings };
    pipeline.variants.set(key, variant);
    return variant;
  }

  async #dispatch(pipeline, slots, grid, group, asThreads, dynamicBytes) {
    const device = this.#device;
    if (
      group.some(
        (v, i) =>
          !v ||
          v >
            [
              device.limits.maxComputeWorkgroupSizeX,
              device.limits.maxComputeWorkgroupSizeY,
              device.limits.maxComputeWorkgroupSizeZ,
            ][i],
      ) ||
      group.reduce((a, b) => a * b, 1) > device.limits.maxComputeInvocationsPerWorkgroup
    )
      throw new RangeError('Invalid workgroup size');
    if (asThreads && grid.some((n, i) => n % group[i] !== 0))
      throw new UnsupportedCompute('Nonuniform dispatch requires partial workgroups');
    const groups = grid.map((n, i) => (asThreads ? n / group[i] : n));
    if (groups.some((n) => n > device.limits.maxComputeWorkgroupsPerDimension))
      throw new RangeError('Dispatch exceeds adapter limits');
    const { gpu, bindings } = await this.#variant(pipeline, group, dynamicBytes);
    const entries = [],
      objects = [],
      readback = [],
      regions = [];
    device.pushErrorScope('validation');
    let scope = true;
    try {
      const encoder = device.createCommandEncoder();
      for (const binding of bindings) {
        const slot = lookup(slots, binding.binding);
        let bytes, target;
        if (slot.bytes) {
          bytes = slot.bytes;
          if (!binding.readOnly) throw new RangeError('Writable inline GPU data');
        } else {
          const buf = lookup(this.#buffers, slot.handle),
            offset = slot.offset;
          if (offset >= buf.size) throw new RangeError('GPU buffer offset out of bounds');
          target = buf.start + offset;
          const end = buf.start + buf.size;
          if (regions.some((r) => r.start < end && target < r.end && (!binding.readOnly || !r.readOnly)))
            throw new RangeError('Overlapping writable GPU bindings');
          regions.push({ start: target, end, readOnly: binding.readOnly });
          bytes = this.#shared().subarray(target, end);
        }
        const size = aligned(bytes.byteLength);
        if (!size || size > device.limits.maxStorageBufferBindingSize)
          throw new RangeError('GPU binding exceeds adapter limits');
        const buffer = device.createBuffer({
          size,
          usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST | GPUBufferUsage.COPY_SRC,
          mappedAtCreation: true,
        });
        objects.push(buffer);
        new Uint8Array(buffer.getMappedRange()).set(bytes);
        buffer.unmap();
        entries.push({ binding: binding.binding, resource: { buffer } });
        if (!binding.readOnly) {
          const to = device.createBuffer({ size, usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST });
          objects.push(to);
          readback.push({ from: buffer, to, size, target, length: bytes.length });
        }
      }
      const pass = encoder.beginComputePass();
      pass.setPipeline(gpu);
      if (entries.length) pass.setBindGroup(0, device.createBindGroup({ layout: gpu.getBindGroupLayout(0), entries }));
      pass.dispatchWorkgroups(...groups);
      pass.end();
      for (const r of readback) encoder.copyBufferToBuffer(r.from, 0, r.to, 0, r.size);
      device.queue.submit([encoder.finish()]);
      const fault = await device.popErrorScope();
      scope = false;
      if (fault) throw new Error('WebGPU validation failed: ' + fault.message);
      await device.queue.onSubmittedWorkDone();
      for (const r of readback) {
        await r.to.mapAsync(GPUMapMode.READ);
        this.#shared().set(new Uint8Array(r.to.getMappedRange(), 0, r.length), r.target);
        r.to.unmap();
      }
    } finally {
      if (scope) await device.popErrorScope();
      for (const buffer of objects) buffer.destroy();
    }
  }

  async #commit(bytes) {
    const records = new Request(bytes);
    let slots = new Map(),
      pipeline,
      dynamicBytes = 0;
    for (let index = 0; index < bytes.length;) {
      const size = records.u32(index + 4);
      if (size < 8 || size % 8) throw new RangeError('Invalid Metal command size');
      const r = new Request(records.slice(index, size));
      index += size;
      switch (r.u16(0)) {
        case 1:
        case 20:
          slots = new Map();
          pipeline = undefined;
          dynamicBytes = 0;
          break;
        case 2:
        case 11:
          break;
        case 3:
          pipeline = lookup(this.#pipelines, r.u64(8));
          break;
        case 4:
          slots.set(r.u32(8), { handle: r.u64(16), offset: r.size(24) });
          break;
        case 5: {
          const slot = lookup(slots, r.u32(8));
          if (!('handle' in slot)) throw new RangeError('Expected GPU buffer');
          slot.offset = r.size(16);
          break;
        }
        case 6:
          slots.set(r.u32(8), { bytes: r.slice(16, r.u32(12)) });
          break;
        case 7:
          if (r.u32(8) !== 0) throw new RangeError('Unsupported threadgroup memory index');
          dynamicBytes = r.u32(12);
          break;
        case 8:
        case 9: {
          if (!pipeline) throw new RangeError('Missing compute pipeline');
          await this.#dispatch(
            pipeline,
            slots,
            [8, 16, 24].map((i) => r.size(i)),
            [32, 40, 48].map((i) => r.size(i)),
            r.u16(0) === 9,
            dynamicBytes,
          );
          break;
        }
        case 21: {
          const src = lookup(this.#buffers, r.u64(8)),
            dst = lookup(this.#buffers, r.u64(24));
          const from = r.size(16),
            to = r.size(32),
            n = r.size(40);
          if (from + n > src.size || to + n > dst.size) throw new RangeError('Invalid GPU copy');
          this.#shared().copyWithin(dst.start + to, src.start + from, src.start + from + n);
          break;
        }
        case 22: {
          const dst = lookup(this.#buffers, r.u64(8)),
            off = r.size(16),
            n = r.size(24);
          if (off + n > dst.size) throw new RangeError('Invalid GPU fill');
          this.#shared().fill(r.u32(32) & 255, dst.start + off, dst.start + off + n);
          break;
        }
        default:
          throw new UnsupportedCompute('Unsupported Metal command');
      }
    }
  }

  #clear() {
    for (const m of [this.#buffers, this.#libraries, this.#functions, this.#pipelines]) m.clear();
  }
  get busy() {
    return (
      this.#active ||
      this.#buffers.size > 0 ||
      this.#libraries.size > 0 ||
      this.#functions.size > 0 ||
      this.#pipelines.size > 0
    );
  }
  close() {
    this.#clear();
    this.#device.destroy();
  }
}
