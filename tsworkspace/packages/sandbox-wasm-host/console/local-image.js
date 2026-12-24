export async function openImage(files) {
  const entries = new Map();
  for (const file of files) {
    const path = file.webkitRelativePath.split('/').slice(1).join('/');
    if (entries.has(path)) throw new Error('Image directory contains duplicate file paths');
    entries.set(path, file);
  }
  function file(path) {
    const asset = entries.get(path);
    if (!asset || !asset.size) throw new Error('Missing image file: ' + path);
    return asset;
  }
  const manifest = file('disk.json');
  if (manifest.size > 8 * 1024 * 1024) throw new Error('Disk manifest exceeds the size limit');
  const disk = JSON.parse(await manifest.text());
  if (disk.version !== 1 || disk.chunkPathTemplate !== 'chunks/{idx}.bin' || !Array.isArray(disk.presentChunks)) {
    throw new Error('Unsupported packed disk manifest');
  }
  const chunks = new Map();
  for (const index of disk.presentChunks) {
    if (!Number.isSafeInteger(index) || index < 0 || chunks.has(index)) throw new Error('Invalid disk chunk index');
    chunks.set(index, file('chunks/' + index + '.bin'));
  }
  let module;
  if (entries.has('runtime.wasm')) {
    module = file('runtime.wasm');
  } else {
    const response = await fetch(new URL('../trogon-sandbox-arm64-core.wasm', import.meta.url), { redirect: 'error' });
    if (!response.ok)
      throw new Error('The bundled core is unavailable. Add a compatible runtime.wasm to the image directory.');
    module = await response.blob();
  }
  return {
    assets: {
      module,
      disk: { size: disk.totalBytes, chunkBytes: disk.chunkSize, compression: disk.compression, chunks },
    },
    file,
  };
}
