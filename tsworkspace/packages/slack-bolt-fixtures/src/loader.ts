import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import vm from 'node:vm';

import ts from 'typescript';

export type ModuleExports = Record<string, unknown>;

export interface LoaderOptions {
  externals: Readonly<Record<string, unknown>>;
  overrides: ReadonlyMap<string, ModuleExports>;
}

const NATIVE_DEPENDENCIES: ReadonlySet<string> = new Set(['raw-body', 'tsscmp']);
const REGISTRY_KEY = Symbol.for('trogonai.slackBoltFixtureRegistry');
const SYNTHETIC_SCHEME = 'slack-bolt-synthetic:';
const FILE_QUERY_KEY = 'slack-bolt-loader';
const nativeImport = vm.runInThisContext('(url) => import(url)', {
  importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
}) as (url: string) => Promise<ModuleExports>;

const COMPILER_OPTIONS: ts.CompilerOptions = {
  module: ts.ModuleKind.ESNext,
  target: ts.ScriptTarget.ES2022,
};

let nextLoaderId = 0;

function registry(): Map<string, ModuleExports> {
  const host = globalThis as Record<PropertyKey, unknown>;
  let map = host[REGISTRY_KEY] as Map<string, ModuleExports> | undefined;
  if (map === undefined) {
    map = new Map<string, ModuleExports>();
    host[REGISTRY_KEY] = map;
  }
  return map;
}

function transpile(source: string, fileName: string): string {
  return ts.transpileModule(source, { compilerOptions: COMPILER_OPTIONS, fileName }).outputText;
}

function syntheticSource(key: string, value: unknown): string {
  const exportsObject: ModuleExports =
    value !== null && typeof value === 'object' ? (value as ModuleExports) : { default: value };
  registry().set(key, exportsObject);
  const lines = [
    `const __mod = globalThis[Symbol.for(${JSON.stringify(REGISTRY_KEY.description!)})].get(${JSON.stringify(key)});`,
  ];
  const hasDefault = Object.prototype.hasOwnProperty.call(exportsObject, 'default');
  lines.push(hasDefault ? 'export default __mod.default;' : 'export default __mod;');
  for (const name of Object.keys(exportsObject)) {
    if (name === 'default' || !/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(name)) continue;
    lines.push(`export const ${name} = __mod[${JSON.stringify(name)}];`);
  }
  return `${lines.join('\n')}\n`;
}

export class TypeScriptLoader {
  readonly #options: LoaderOptions;
  readonly #id = String(++nextLoaderId);
  readonly #keys: string[] = [];
  readonly #hooks: ReturnType<typeof registerHooks>;

  constructor(options: LoaderOptions) {
    this.#options = options;
    const loaderId = this.#id;
    const makeKey = (kind: string, name: string): string => {
      const key = `${loaderId}:${kind}:${name}`;
      this.#keys.push(key);
      return key;
    };

    this.#hooks = registerHooks({
      resolve: (specifier, context, nextResolve) => {
        const parent = context.parentURL;
        const isManagedParent =
          parent !== undefined &&
          parent.startsWith('file:') &&
          new URL(parent).searchParams.get(FILE_QUERY_KEY) === loaderId;

        if (!isManagedParent) {
          return nextResolve(specifier, context);
        }

        const importer = fileURLToPath(parent);
        if (specifier.startsWith('.')) {
          const resolved = resolveRelative(path.dirname(importer), specifier);
          if (this.#options.overrides.has(resolved)) {
            return {
              url: `${SYNTHETIC_SCHEME}//${loaderId}/override/${encodeURIComponent(resolved)}`,
              shortCircuit: true,
            };
          }
          const url = pathToFileURL(resolved);
          url.searchParams.set(FILE_QUERY_KEY, loaderId);
          return { url: url.href, shortCircuit: true };
        }

        if (Object.prototype.hasOwnProperty.call(this.#options.externals, specifier)) {
          return {
            url: `${SYNTHETIC_SCHEME}//${loaderId}/external/${encodeURIComponent(specifier)}`,
            shortCircuit: true,
          };
        }

        if (specifier.startsWith('node:') || NATIVE_DEPENDENCIES.has(specifier)) {
          return nextResolve(specifier, { ...context, parentURL: import.meta.url });
        }

        throw new Error(`Unexpected import "${specifier}" from ${importer}; add a stub or an override`);
      },
      load: (url, context, nextLoad) => {
        if (url.startsWith(`${SYNTHETIC_SCHEME}//${loaderId}/`)) {
          const parsed = new URL(url);
          const [, kind, encoded] = parsed.pathname.split('/');
          const name = decodeURIComponent(encoded ?? '');
          const value = kind === 'override' ? this.#options.overrides.get(name) : this.#options.externals[name];
          return {
            format: 'module',
            shortCircuit: true,
            source: syntheticSource(makeKey(kind ?? 'external', name), value),
          };
        }

        if (url.startsWith('file:') && new URL(url).searchParams.get(FILE_QUERY_KEY) === loaderId) {
          const filePath = fileURLToPath(url);
          return {
            format: 'module',
            shortCircuit: true,
            source: transpile(readFileSync(filePath, 'utf8'), filePath),
          };
        }

        return nextLoad(url, context);
      },
    });
  }

  async load(file: string): Promise<ModuleExports> {
    const resolved = path.resolve(file);
    const override = this.#options.overrides.get(resolved);
    if (override !== undefined) {
      return override;
    }
    const url = pathToFileURL(resolved);
    url.searchParams.set(FILE_QUERY_KEY, this.#id);
    const namespace = await nativeImport(url.href);
    return { ...namespace };
  }

  close(): void {
    this.#hooks.deregister();
    const map = registry();
    for (const key of this.#keys) {
      map.delete(key);
    }
  }
}

function resolveRelative(directory: string, specifier: string): string {
  const base = path.resolve(directory, specifier);
  const candidates = [base, `${base}.ts`, path.join(base, 'index.ts')];
  const found = candidates.find((candidate) => candidate.endsWith('.ts') && existsSync(candidate));
  if (found === undefined) {
    throw new Error(`Cannot resolve "${specifier}" from ${directory}`);
  }
  return found;
}

export function extractBlock(source: string, start: RegExp, opener: RegExp): string {
  const startMatch = start.exec(source);
  if (startMatch === null) {
    throw new Error(`Block start ${start} not found`);
  }
  const fromStart = source.slice(startMatch.index);
  const openerMatch = opener.exec(fromStart);
  if (openerMatch === null) {
    throw new Error(`Block opener ${opener} not found after ${start}`);
  }

  let depth = 0;
  for (let index = openerMatch.index + openerMatch[0].length - 1; index < fromStart.length; index += 1) {
    const character = fromStart[index];
    if (character === '{') {
      depth += 1;
    } else if (character === '}') {
      depth -= 1;
      if (depth === 0) {
        return fromStart.slice(0, index + 1);
      }
    }
  }
  throw new Error(`Block starting at ${start} is not balanced`);
}

export function evaluateSnippet(code: string, scope: Readonly<Record<string, unknown>>): unknown {
  const names = Object.keys(scope);
  const javascript = transpile(code, 'snippet.ts');
  const wrapper = vm.runInThisContext(`(function (${names.join(', ')}) {${javascript}\n})`, {
    filename: 'snippet.ts',
  }) as (...args: unknown[]) => unknown;
  return wrapper(...names.map((name) => scope[name]));
}
