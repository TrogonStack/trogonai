import { validMirrorPath } from '../src/network.js';

export function packageMirror(files) {
  const mirror = new Map();
  let directory;
  for (const file of files) {
    if (!(file instanceof File)) throw new TypeError('The package mirror requires files from the directory picker.');
    const relative = file.webkitRelativePath;
    const separator = typeof relative === 'string' ? relative.indexOf('/') : -1;
    if (separator < 1) throw new Error('Select one directory for the package mirror.');
    const root = relative.slice(0, separator);
    if (root === '.' || root === '..' || root.includes('\\') || /^[A-Za-z]:$/.test(root)) {
      throw new Error('Invalid package mirror directory.');
    }
    if (directory !== undefined && root !== directory) throw new Error('Select one directory for the package mirror.');
    directory = root;
    const path = relative.slice(separator);
    if (!validMirrorPath(path) || path.slice(path.lastIndexOf('/') + 1) !== file.name) {
      throw new Error(
        'Unsupported package mirror path. Use letters, numbers, dots, dashes, underscores or plus signs.',
      );
    }
    if (mirror.has(path)) throw new Error('Duplicate package mirror path.');
    mirror.set(path, file);
  }
  for (const path of mirror.keys()) {
    for (let i = path.indexOf('/', 1); i !== -1; i = path.indexOf('/', i + 1)) {
      if (mirror.has(path.slice(0, i))) throw new Error('A package mirror path names both a directory and a file.');
    }
  }
  return mirror.size ? { mirror } : undefined;
}
