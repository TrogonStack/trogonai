import assert from 'node:assert/strict';
import test from 'node:test';

import { packageMirror } from '../console/local-mirror.js';

function selected(relativePath, content = '', name = relativePath.split('/').at(-1)) {
  const file = new File([content], name);
  Object.defineProperty(file, 'webkitRelativePath', { value: relativePath });
  return file;
}

test('no selected package directory leaves the guest network offline', () => {
  assert.equal(packageMirror([]), undefined);
});

test('packages keep their exact paths and bytes relative to one selected directory', () => {
  const metadata = selected('My packages/repository/index.json', 'index');
  const packageFile = selected('My packages/repository/library-1.2+arm64.pkg', 'package');
  const empty = selected('My packages/empty');
  const grant = packageMirror([metadata, packageFile, empty]);
  assert.deepEqual([...grant.mirror.keys()], ['/repository/index.json', '/repository/library-1.2+arm64.pkg', '/empty']);
  assert.equal(grant.mirror.get('/repository/index.json'), metadata);
  assert.equal(grant.mirror.get('/repository/library-1.2+arm64.pkg'), packageFile);
  assert.equal(grant.mirror.get('/empty'), empty);
  assert.deepEqual(Object.keys(grant), ['mirror']);
});

test('ambiguous or unsupported selections are rejected as a whole', () => {
  for (const relative of [
    'no-directory',
    '/absolute',
    'C:/drive',
    '../escape',
    './ambiguous',
    'root/../escape',
    'root/./name',
    'root//double',
    'root/trailing/',
    'root/encoded%2fpath',
    'root/query?x',
    'root/back\\slash',
    'root/name with space',
    'root/name#fragment',
    'root/line\nbreak',
  ]) {
    assert.throws(() => packageMirror([selected(relative)]), /package mirror/i, relative);
  }
  assert.throws(() => packageMirror([{ webkitRelativePath: 'root/package', name: 'package' }]), /package mirror/i);
  const file = selected('root/repository');
  for (const pair of [
    [file, file],
    [file, selected('other/archive')],
    [file, selected('root/repository/file')],
    [selected('root/repository/file'), file],
    [selected('root/right', 'data', 'wrong')],
  ]) {
    assert.throws(() => packageMirror(pair), /package mirror/i);
  }
});
