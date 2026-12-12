export async function checkMetalTranslation(moduleBytes, library, { tiled = false } = {}) {
  const { instance } = await WebAssembly.instantiate(moduleBytes, { env: { host_fetch_disk_chunk: () => -1 } });
  const api = instance.exports;
  const utf8 = new TextEncoder(),
    text = new TextDecoder();
  function withInput(data, run) {
    const p = api.wasm_alloc(data.length);
    if (!p) throw new Error('Could not allocate input');
    try {
      new Uint8Array(api.memory.buffer, p, data.length).set(data);
      return run(p, data.length);
    } finally {
      api.wasm_dealloc(p, data.length);
    }
  }
  function result(size, operation) {
    if (size <= 0) throw new Error(operation + ' failed with compiler status ' + size);
    return text.decode(new Uint8Array(api.memory.buffer, api.vm_metal_compile_out_ptr(), size));
  }
  const kernels = withInput(library, (p, n) => result(api.vm_metal_list_metallib_kernels(p, n), 'List Metal kernels'))
    .split('\0')
    .filter(Boolean);
  const original = 'add_bias,add_scaled,multiply_matrices';
  const directory = kernels.join(',');
  if (tiled && !kernels.includes('multiply_matrices_tiled')) throw new Error('Missing tiled test kernel');
  if (directory !== original && directory !== original + ',multiply_matrices_tiled')
    throw new Error('Incorrect Metal kernel directory');
  const adapter = await navigator.gpu?.requestAdapter();
  if (!adapter) throw new Error('Missing WebGPU adapter');
  if (adapter.info.isFallbackAdapter) throw new Error('Hardware GPU acceptance requires a non-fallback adapter');
  const device = await adapter.requestDevice();
  const words = Uint32Array.from({ length: 16 }, (_, i) => (i + 1) * 19);
  const dim = 64;
  const left = Float32Array.from({ length: dim * dim }, (_, i) => (i % 13) - 6);
  const right = Float32Array.from({ length: dim * dim }, (_, i) => (i % 17) - 8);
  const product = new Float32Array(dim * dim);
  for (let y = 0; y < dim; y++)
    for (let x = 0; x < dim; x++) {
      let sum = 0;
      for (let k = 0; k < dim; k++) sum += left[y * dim + k] * right[k * dim + x];
      product[y * dim + x] = sum;
    }
  const matrix = {
    name: tiled ? 'multiply_matrices_tiled' : 'multiply_matrices',
    inputs: [
      [0, left],
      [1, right],
    ],
    output: 2,
    expected: product,
    group: tiled ? [16, 16, 1] : [8, 8, 1],
    grid: tiled ? [4, 4, 1] : [8, 8, 1],
  };
  const cases = tiled
    ? [matrix]
    : [
        {
          name: 'add_bias',
          inputs: [[0, words]],
          output: 1,
          expected: words.map((n) => n + 7),
          group: [4, 1, 1],
          grid: [4, 1, 1],
        },
        {
          name: 'add_scaled',
          inputs: [[1, words]],
          output: 2,
          expected: words.map((n) => 3 * n + 8),
          group: [4, 1, 1],
          grid: [4, 1, 1],
        },
        matrix,
      ];
  try {
    for (const { name, inputs, output, expected, group, grid } of cases) {
      const spec = withInput(library, (p, n) =>
        withInput(utf8.encode(name), (np, nn) =>
          withInput(new Uint8Array(4), (cp, cn) =>
            JSON.parse(result(api.vm_metal_compile_metallib(p, n, np, nn, ...group, cp, cn, 0), 'Compile ' + name)),
          ),
        ),
      );
      if (
        spec.bindings.length !== inputs.length + 1 ||
        !inputs.every(([slot]) => spec.bindings.some((b) => b.binding === slot && b.readOnly)) ||
        !spec.bindings.some((b) => b.binding === output && !b.readOnly)
      )
        throw new Error('Metal binding mismatch for ' + name);
      if (tiled && (!/\bvar\s*<\s*workgroup\s*>/.test(spec.wgsl) || !/\bworkgroupBarrier\s*\(/.test(spec.wgsl)))
        throw new Error('Tiled translation must use workgroup memory and a workgroup barrier');
      const pipeline = await device.createComputePipelineAsync({
        layout: 'auto',
        compute: { module: device.createShaderModule({ code: spec.wgsl }), entryPoint: spec.entryPoint },
      });
      const objects = [];
      function buffer(size, usage) {
        const b = device.createBuffer({ size, usage });
        objects.push(b);
        return b;
      }
      try {
        const entries = inputs.map(([binding, data]) => {
          const b = buffer(data.byteLength, GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST);
          device.queue.writeBuffer(b, 0, data);
          return { binding, resource: { buffer: b } };
        });
        const size = expected.byteLength;
        const out = buffer(size, GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_SRC | GPUBufferUsage.COPY_DST);
        device.queue.writeBuffer(out, 0, new Uint32Array(expected.length).fill(0xffffffff));
        const readback = buffer(size, GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST);
        entries.push({ binding: output, resource: { buffer: out } });
        const encoder = device.createCommandEncoder();
        const pass = encoder.beginComputePass();
        pass.setPipeline(pipeline);
        pass.setBindGroup(0, device.createBindGroup({ layout: pipeline.getBindGroupLayout(0), entries }));
        pass.dispatchWorkgroups(...grid);
        pass.end();
        encoder.copyBufferToBuffer(out, 0, readback, 0, size);
        device.queue.submit([encoder.finish()]);
        await readback.mapAsync(GPUMapMode.READ);
        const answer = new expected.constructor(readback.getMappedRange());
        const mismatch = answer.findIndex((n, i) => n !== expected[i]);
        if (mismatch >= 0)
          throw new Error(
            name + ' returned ' + answer[mismatch] + ' instead of ' + expected[mismatch] + ' at ' + mismatch,
          );
        readback.unmap();
      } finally {
        for (const b of objects) b.destroy();
      }
    }
  } finally {
    device.destroy();
    api.vm_destroy();
  }
  return JSON.stringify({
    status: 'pass',
    vendor: adapter.info.vendor,
    architecture: adapter.info.architecture,
    checkedMatrixElements: product.length,
    matrixKernel: matrix.name,
    matrixWorkgroups: matrix.grid,
    matrixWorkgroupSize: matrix.group,
  });
}
