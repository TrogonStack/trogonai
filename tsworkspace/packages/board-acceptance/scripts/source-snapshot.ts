import { createHash } from 'node:crypto';
import type { Stats } from 'node:fs';
import { chmod, lstat, mkdir, readlink, symlink, writeFile } from 'node:fs/promises';
import { dirname, isAbsolute, join, relative, resolve } from 'node:path';

import { z } from 'zod';

import { PackagingError } from './packaging-error.ts';

export const sourceSchema = z.strictObject({
  commit: z.string().regex(/^[a-f0-9]{40}$/),
  tree: z.string().regex(/^[a-f0-9]{40}$/),
  dirty: z.boolean(),
  changesSha256: z.string().regex(/^[a-f0-9]{64}$/),
});

const pathSchema = z
  .string()
  .min(1)
  .refine((path) => !isAbsolute(path) && !path.split('/').includes('..') && !path.includes('\0'));
const entrySchema = z.strictObject({
  path: pathSchema,
  mode: z.enum(['100644', '100755', '120000']),
  object: z.string().regex(/^[a-f0-9]{40}$/),
  permissions: z.number().int().min(0).max(0o7777),
});
const scalar = (value: string) => value.replace(/\r?\n$/, '');

async function sourceParents(
  repository: string,
  path: string,
): Promise<{ path: string; identity: Stats }[] | undefined> {
  const parents: { path: string; identity: Stats }[] = [];
  let directory = repository;
  for (const segment of ['', ...path.split('/').slice(0, -1)]) {
    directory = join(directory, segment);
    const identity = await lstat(directory).catch((error: unknown) => {
      if (error instanceof Error && 'code' in error && error.code === 'ENOENT') return undefined;
      throw error;
    });
    if (!identity) return undefined;
    if (!identity.isDirectory()) throw new PackagingError('source_link_escape');
    parents.push({ path: directory, identity });
  }
  return parents;
}

async function checkParents(parents: { path: string; identity: Stats }[]): Promise<void> {
  for (const parent of parents) {
    const current = await lstat(parent.path);
    if (!current.isDirectory()) throw new PackagingError('source_link_escape');
    if (current.dev !== parent.identity.dev || current.ino !== parent.identity.ino)
      throw new PackagingError('file_changed');
  }
}

export async function captureSource(
  repository: string,
  destination: string,
  git: (args: string[]) => string,
  readRegularFile: (path: string, expected: Stats) => Promise<Buffer>,
): Promise<z.infer<typeof sourceSchema>> {
  try {
    const commit = sourceSchema.shape.commit.parse(scalar(git(['rev-parse', 'HEAD'])));
    const tree = sourceSchema.shape.tree.parse(scalar(git(['rev-parse', `${commit}^{tree}`])));
    const base = new Map<string, z.infer<typeof entrySchema>>();
    for (const record of git(['ls-tree', '-r', '-z', commit]).split('\0').filter(Boolean)) {
      const separator = record.indexOf('\t');
      const [mode, kind, object] = record.slice(0, separator).split(' ');
      if (separator < 0 || kind !== 'blob') throw new PackagingError('source_capture_failed');
      const entry = entrySchema.parse({
        path: record.slice(separator + 1),
        mode,
        object,
        permissions: mode === '120000' ? 0o777 : mode === '100755' ? 0o755 : 0o644,
      });
      base.set(entry.path, entry);
    }
    const names = z
      .array(pathSchema)
      .parse(git(['ls-files', '--cached', '--others', '--exclude-standard', '-z']).split('\0').filter(Boolean));
    const captured = new Map<string, z.infer<typeof entrySchema> & { sha256: string }>();
    for (const path of [...new Set(names)].sort()) {
      const parents = await sourceParents(repository, path);
      if (!parents) continue;
      const input = join(repository, path);
      const info = await lstat(input).catch((error: unknown) => {
        if (error instanceof Error && 'code' in error && error.code === 'ENOENT') return undefined;
        throw error;
      });
      if (!info || info.isDirectory()) continue;
      const output = join(destination, path);
      await mkdir(dirname(output), { recursive: true, mode: 0o700 });
      let bytes: Buffer;
      let mode: z.infer<typeof entrySchema>['mode'];
      if (info.isSymbolicLink()) {
        const text = await readlink(input);
        const target = relative(destination, resolve(dirname(output), text));
        if (isAbsolute(text) || target === '..' || target.startsWith('../'))
          throw new PackagingError('source_link_escape');
        bytes = Buffer.from(text);
        mode = '120000';
        await checkParents(parents);
        await symlink(text, output);
      } else {
        bytes = await readRegularFile(input, info);
        await checkParents(parents);
        mode = info.mode & 0o111 ? '100755' : '100644';
        await writeFile(output, bytes, { flag: 'wx', mode: info.mode & 0o7777 });
        await chmod(output, info.mode & 0o7777);
      }
      const object = createHash('sha1').update(`blob ${bytes.length}\0`).update(bytes).digest('hex');
      captured.set(path, {
        ...entrySchema.parse({ path, mode, object, permissions: mode === '120000' ? 0o777 : info.mode & 0o7777 }),
        sha256: createHash('sha256').update(bytes).digest('hex'),
      });
    }
    const changes = [...new Set([...base.keys(), ...captured.keys()])].sort().flatMap((path) => {
      const before = base.get(path);
      const after = captured.get(path);
      if (
        before?.object === after?.object &&
        before?.mode === after?.mode &&
        before?.permissions === after?.permissions
      )
        return [];
      return [after ?? { path, deleted: true }];
    });
    return sourceSchema.parse({
      commit,
      tree,
      dirty: changes.length > 0,
      changesSha256: createHash('sha256')
        .update(JSON.stringify(changes) + '\n')
        .digest('hex'),
    });
  } catch (error) {
    if (error instanceof PackagingError) throw error;
    throw new PackagingError('source_capture_failed', error);
  }
}
