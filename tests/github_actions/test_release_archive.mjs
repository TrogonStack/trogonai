import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';

const root = fileURLToPath(new URL('../../', import.meta.url));
const task = path.join(root, '.config/mise/tasks/github/workflows/release-sandbox-dev/package-release-binaries');
for (const tar of ['/usr/bin/tar', '/opt/homebrew/bin/gtar']) {
  test(`release archive has portable ownership and verified payload (${tar})`, { skip: !fs.existsSync(tar) }, (t) => {
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'release-archive-'));
    t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
    const bin = path.join(directory, 'bin');
    const target = path.join(directory, 'target');
    const output = path.join(directory, 'out');
    fs.mkdirSync(bin);
    fs.mkdirSync(path.join(target, 'release'), { recursive: true });
    fs.copyFileSync('/usr/bin/true', path.join(target, 'release/probe'));
    if (process.platform === 'darwin') {
      const attribute = spawnSync('/usr/bin/xattr', ['-w', 'com.apple.metadata:release-fixture', 'fixture', path.join(target, 'release/probe')], { encoding: 'utf8' });
      assert.equal(attribute.status, 0, attribute.stderr);
    }
    fs.symlinkSync(tar, path.join(bin, 'tar'));
    fs.writeFileSync(path.join(bin, 'cargo'), `#!${process.execPath}\nprocess.stdout.write(JSON.stringify({target_directory:${JSON.stringify(target)}}));\n`, { mode: 0o755 });
    const result = spawnSync('/bin/bash', [task], { encoding: 'utf8', env: {
      ...process.env, PATH: `${bin}${path.delimiter}${process.env.PATH}`,
      GITHUB_WORKSPACE: root, SANDBOX_DEV_BINARIES: 'probe', RELEASE_VERSION: 'fixture',
      PLATFORM: 'linux-arm64', WITH_NATS_SERVER: 'false', OUTPUT_DIR: output,
    } });
    assert.equal(result.status, 0, result.stderr);
    const archive = path.join(output, 'trogon-sandbox-dev-fixture-linux-arm64.tar.gz');
    const inspect = spawnSync('python3', ['-c', `
import hashlib,json,pathlib,tarfile,sys
p=pathlib.Path(sys.argv[1])
with tarfile.open(p) as archive:
 members=archive.getmembers()
 files={m.name.split('/',1)[1]:archive.extractfile(m).read() for m in members if m.isfile()}
 checks=files['SHA256SUMS'].decode().splitlines()
 print(json.dumps({'metadata':[{'uid':m.uid,'gid':m.gid,'uname':m.uname,'gname':m.gname} for m in members], 'appledouble':any('/._' in m.name or m.name.startswith('._') for m in members), 'payload_valid':all(hashlib.sha256(files[line.split(None,1)[1]]).hexdigest()==line.split()[0] for line in checks), 'outer_valid':p.with_suffix(p.suffix+'.sha256').read_text().split()[0]==hashlib.sha256(p.read_bytes()).hexdigest(), 'files':sorted(files)}))
`, archive], { encoding: 'utf8' });
    assert.equal(inspect.status, 0, inspect.stderr);
    const proof = JSON.parse(inspect.stdout);
    assert.equal(proof.appledouble, false);
    assert.equal(proof.payload_valid, true);
    assert.equal(proof.outer_valid, true);
    assert.deepEqual(proof.files, ['SHA256SUMS', 'probe']);
    for (const member of proof.metadata) {
      assert.equal(member.uid, 0);
      assert.equal(member.gid, 0);
      assert.ok(['', 'root'].includes(member.uname));
      assert.ok(['', 'root'].includes(member.gname));
    }
  });
}
